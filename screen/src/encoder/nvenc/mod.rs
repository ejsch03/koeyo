//! NVENC, the encoder in NVIDIA's GPUs (as remdes uses it).
//!
//! Encodes HEVC in an ultra-low-latency configuration, straight from a texture, so that
//! pictures never leave the GPU.

#[allow(
    non_upper_case_globals,
    non_camel_case_types,
    non_snake_case,
    dead_code,
    unused_imports,
    unsafe_op_in_unsafe_fn,
    clippy::all
)]
mod sys;

use anyhow::{Result, anyhow, bail};
use std::{
    ffi::{CStr, c_void},
    mem, ptr,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use tracing::{info, warn};

use crate::hevc::{self, nal};

use super::{
    EncoderConfig, LEAST_RISE, MOST_INPUTS, Out, SLICES, Source, references::References,
    references_kept,
};
use windows::{
    Win32::{
        Graphics::Direct3D11::ID3D11Texture2D,
        System::LibraryLoader::{GetProcAddress, LoadLibraryW},
    },
    core::{Interface, s, w},
};

/// The order of the bytes in a `B8G8R8A8` texture, as NVENC calls it.
const BGRA: sys::NV_ENC_BUFFER_FORMAT = sys::NV_ENC_BUFFER_FORMAT_ARGB;

/// Sessions have room for pictures up to the next multiple of this size, so that a window
/// that grows doesn't take another one each time.
const ROOM: u32 = 128;

/// How often NVENC is asked for more of a frame, while it's encoding the rest. (Windows makes
/// half a millisecond of it.)
const POLL_EVERY: Duration = Duration::from_micros(100);

/// NVENC has no slice of a frame sooner than this many nanoseconds for each of its pixels, so
/// it's not asked before. (An RTX 3070 at full speed takes 0.33 for 3840x2160, and more for less.)
const SOONEST: f64 = 0.2;

/// How long it takes at most to get a frame that was done before.
const AT_ONCE: Duration = Duration::from_millis(1);

/// What `NV_ENC_LOCK_BITSTREAM::hwEncodeStatus` says of a frame that's all encoded. The
/// header doesn't say; NVIDIA's examples on their forum go by it. On an RTX 3070 (driver
/// 620) it's 0 until the frame starts, 1 while it's encoded and 2 once it's done; the lock
/// that sees 2 gets the whole frame, and a lock after that gets nothing.
const ENCODED: u32 = 2;

/// Nobody sees a difference to pictures that are finer than with this QP, so none get any finer.
/// Without it, NVENC spends all of the bitrate, however easy they are. With it, a game that
/// isn't demanding takes 40 % less of 20 Mbit/s, at 46.6 dB instead of 47.4.
const FINEST_QP: u32 = 20;

/// The average QP that's as good as that.
const GOOD_QP: u32 = FINEST_QP + 1;

/// NVENC looks at each picture in a quarter of its size first, if there are no more pixels a
/// second than this: 4K at 60 fps, which takes an RTX 3070 12 ms for each instead of 10. (At
/// 1440p, it's 6 instead of 5.) That finds what moved far, so text that scrolls takes a fifth of
/// the bits. And pictures keep to their share of the bitrate, instead of taking up to 40 % more
/// when there's little, which takes the network longer than this takes.
const TWO_PASSES: u64 = 3840 * 2160 * 60;

/// Frames whose slices weren't seen to be done in time, one after another, or frames
/// whose start went out but turned out otherwise: after this many, frames go out whole.
const GIVE_UP: u32 = 3;

// The `*_VER` macros from nvEncodeAPI.h (bindgen can't expand function-like macros).
const fn struct_ver(ver: u32) -> u32 {
    sys::NVENCAPI_VERSION | (ver << 16) | (0x7 << 28)
}
const FUNCTION_LIST_VER: u32 = struct_ver(2);
const OPEN_SESSION_VER: u32 = struct_ver(1);
const CAPS_PARAM_VER: u32 = struct_ver(1);
const CONFIG_VER: u32 = struct_ver(8) | (1 << 31);
const PRESET_CONFIG_VER: u32 = struct_ver(4) | (1 << 31);
const INITIALIZE_PARAMS_VER: u32 = struct_ver(6) | (1 << 31);
const REGISTER_RESOURCE_VER: u32 = struct_ver(4);
const MAP_INPUT_RESOURCE_VER: u32 = struct_ver(4);
const CREATE_BITSTREAM_BUFFER_VER: u32 = struct_ver(1);
const PIC_PARAMS_VER: u32 = struct_ver(6) | (1 << 31);
const LOCK_BITSTREAM_VER: u32 = struct_ver(1) | (1 << 31);
const RECONFIGURE_PARAMS_VER: u32 = struct_ver(1) | (1 << 31);

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> sys::GUID {
    sys::GUID {
        Data1: data1,
        Data2: data2,
        Data3: data3,
        Data4: data4,
    }
}

fn same_guid(a: &sys::GUID, b: &sys::GUID) -> bool {
    (a.Data1, a.Data2, a.Data3, a.Data4) == (b.Data1, b.Data2, b.Data3, b.Data4)
}

const CODEC_HEVC: sys::GUID = guid(
    0x790cdc88,
    0x4522,
    0x4d7b,
    [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03],
);
const PROFILE_HEVC_MAIN: sys::GUID = guid(
    0xb514c39a,
    0xb55b,
    0x40fa,
    [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec],
);

/// P1, the fastest of seven.
const PRESET: sys::GUID = guid(
    0xfc0a8d3e,
    0x45f8,
    0x4cf8,
    [0x80, 0xc7, 0x29, 0x88, 0x71, 0x59, 0x0e, 0xbf],
);

fn status_name(status: sys::NVENCSTATUS) -> String {
    const NAMES: [&str; 27] = [
        "SUCCESS",
        "ERR_NO_ENCODE_DEVICE",
        "ERR_UNSUPPORTED_DEVICE",
        "ERR_INVALID_ENCODERDEVICE",
        "ERR_INVALID_DEVICE",
        "ERR_DEVICE_NOT_EXIST",
        "ERR_INVALID_PTR",
        "ERR_INVALID_EVENT",
        "ERR_INVALID_PARAM",
        "ERR_INVALID_CALL",
        "ERR_OUT_OF_MEMORY",
        "ERR_ENCODER_NOT_INITIALIZED",
        "ERR_UNSUPPORTED_PARAM",
        "ERR_LOCK_BUSY",
        "ERR_NOT_ENOUGH_BUFFER",
        "ERR_INVALID_VERSION",
        "ERR_MAP_FAILED",
        "ERR_NEED_MORE_INPUT",
        "ERR_ENCODER_BUSY",
        "ERR_EVENT_NOT_REGISTERD",
        "ERR_GENERIC",
        "ERR_INCOMPATIBLE_CLIENT_KEY",
        "ERR_UNIMPLEMENTED",
        "ERR_RESOURCE_REGISTER_FAILED",
        "ERR_RESOURCE_NOT_REGISTERED",
        "ERR_RESOURCE_NOT_MAPPED",
        "ERR_NEED_MORE_OUTPUT",
    ];
    match NAMES.get(status as usize) {
        Some(name) => format!("NV_ENC_{name}"),
        None => format!("NVENC status {status}"),
    }
}

/// The driver's NVENC entry points.
struct Api(sys::NV_ENCODE_API_FUNCTION_LIST);

// SAFETY: the table only holds function pointers into the driver. Sessions created
// through it are never used from two threads at once (see `Encoder`).
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

/// Loads the driver's library once and returns its function table.
fn api() -> Result<&'static sys::NV_ENCODE_API_FUNCTION_LIST> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    match API.get_or_init(|| load().map_err(|e| format!("{e:#}"))) {
        Ok(api) => Ok(&api.0),
        Err(e) => Err(anyhow!("{e}")),
    }
}

/// The driver library's two exported entry points.
unsafe fn entry_points() -> Result<(*const c_void, *const c_void)> {
    unsafe {
        let lib = LoadLibraryW(w!("nvEncodeAPI64.dll")).map_err(|e| {
            anyhow!("NVENC unavailable ({e}); an NVIDIA GPU and driver are required")
        })?;
        let get_max = GetProcAddress(lib, s!("NvEncodeAPIGetMaxSupportedVersion"))
            .ok_or_else(|| anyhow!("nvEncodeAPI64.dll lacks NvEncodeAPIGetMaxSupportedVersion"))?;
        let create = GetProcAddress(lib, s!("NvEncodeAPICreateInstance"))
            .ok_or_else(|| anyhow!("nvEncodeAPI64.dll lacks NvEncodeAPICreateInstance"))?;
        Ok((get_max as *const c_void, create as *const c_void))
    }
}

fn load() -> Result<Api> {
    type GetMaxSupportedVersion = unsafe extern "C" fn(*mut u32) -> sys::NVENCSTATUS;
    type CreateInstance =
        unsafe extern "C" fn(*mut sys::NV_ENCODE_API_FUNCTION_LIST) -> sys::NVENCSTATUS;

    // SAFETY: the library is never unloaded, so the function pointers stay valid; the
    // transmutes match the signatures declared in nvEncodeAPI.h.
    unsafe {
        let (get_max, create) = entry_points()?;
        let get_max: GetMaxSupportedVersion = mem::transmute(get_max);
        let create: CreateInstance = mem::transmute(create);

        let mut max = 0;
        if get_max(&mut max) != sys::NV_ENC_SUCCESS {
            bail!("NvEncodeAPIGetMaxSupportedVersion failed");
        }
        let (major, minor) = (sys::NVENCAPI_MAJOR_VERSION, sys::NVENCAPI_MINOR_VERSION);
        if max < (major << 4 | minor) {
            bail!(
                "the NVIDIA driver supports NVENC API {}.{} but {major}.{minor} is required; update the driver",
                max >> 4,
                max & 0xf
            );
        }

        let mut list: sys::NV_ENCODE_API_FUNCTION_LIST = mem::zeroed();
        list.version = FUNCTION_LIST_VER;
        let status = create(&mut list);
        if status != sys::NV_ENC_SUCCESS {
            bail!("NvEncodeAPICreateInstance failed: {}", status_name(status));
        }
        Ok(Api(list))
    }
}

/// One NVENC session encoding an HEVC stream.
pub struct Encoder {
    api: &'static sys::NV_ENCODE_API_FUNCTION_LIST,
    session: *mut c_void,
    /// The textures it read, and what NVENC knows them as. The last one comes last.
    inputs: Vec<(ID3D11Texture2D, sys::NV_ENC_REGISTERED_PTR)>,
    /// The input the last frame was encoded from, still mapped (see [`Encoder::release`]).
    mapped: sys::NV_ENC_INPUT_PTR,
    bitstream: sys::NV_ENC_OUTPUT_PTR,
    width: u32,
    height: u32,
    /// The largest picture there's room for.
    most: (u32, u32),
    frame_idx: u32,
    force_keyframe: bool,
    /// The frames later ones may be predicted from.
    references: References,
    /// The average QP of the last frame: 0 (perfect) to 51.
    qp: u32,
    /// The configuration the session runs with; boxed, as NVENC is handed its address.
    config: Box<sys::NV_ENC_CONFIG>,
    fps: u32,
    bitrate: u32,
    /// Whether the GPU can change the bitrate without restarting the stream.
    dynamic_bitrate: bool,
    /// Whether the GPU can change the size without another session.
    dynamic_size: bool,
    /// Whether the session writes out each slice once it's done, to be handed over early
    /// (see [`Out::early`]).
    subframe: bool,
    /// Where slices start, which NVENC writes into: it insists on room for one per 16x16
    /// block.
    slice_offsets: Vec<u32>,
    /// Slices in a frame, as the last one told: frames aren't handed over early until one
    /// has.
    slices: u32,
    /// Frames in a row whose slices weren't seen to be done in time, and frames whose
    /// start went out but turned out otherwise (see [`GIVE_UP`]).
    late: u32,
    spoiled: u32,
}

// SAFETY: an NVENC session can be driven from any thread as long as calls don't overlap,
// which `&mut self` on every method guarantees.
unsafe impl Send for Encoder {}

impl Encoder {
    /// Opens a session. That takes long, and so does closing it: see [`Encoder::reuse`].
    pub fn new(source: &Source, cfg: &EncoderConfig) -> Result<Self> {
        let api = api()?;
        let (width, height) = source.size;

        let mut params: sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS = unsafe { mem::zeroed() };
        params.version = OPEN_SESSION_VER;
        params.deviceType = sys::NV_ENC_DEVICE_TYPE_DIRECTX;
        params.device = source.gpu.device.as_raw();
        params.apiVersion = sys::NVENCAPI_VERSION;

        let mut session = ptr::null_mut();
        let status = unsafe { (api.nvEncOpenEncodeSessionEx.unwrap())(&mut params, &mut session) };

        // Built before checking `status`: NVENC requires destroying even a session
        // that failed to open, which `Drop` takes care of.
        let mut enc = Self {
            api,
            session,
            inputs: Vec::new(),
            mapped: ptr::null_mut(),
            bitstream: ptr::null_mut(),
            width,
            height,
            most: (width, height),
            frame_idx: 0,
            force_keyframe: false,
            references: References::new(0),
            qp: 51,
            config: Box::new(unsafe { mem::zeroed() }),
            fps: cfg.fps.max(1),
            bitrate: cfg.bitrate,
            dynamic_bitrate: false,
            dynamic_size: false,
            subframe: true,
            slice_offsets: Vec::new(),
            slices: 0,
            late: 0,
            spoiled: 0,
        };
        match status {
            sys::NV_ENC_SUCCESS => {}
            sys::NV_ENC_ERR_NO_ENCODE_DEVICE
            | sys::NV_ENC_ERR_UNSUPPORTED_DEVICE
            | sys::NV_ENC_ERR_INVALID_DEVICE => {
                bail!("the GPU has no NVENC ({})", status_name(status))
            }
            _ => bail!("opening an NVENC session failed: {}", status_name(status)),
        }

        enc.check_support()?;
        enc.initialize(cfg)?;
        enc.create_bitstream()?;
        enc.input(&source.texture)?;
        enc.introduce();
        Ok(enc)
    }

    /// Says what it encodes.
    fn introduce(&self) {
        info!(
            size = ?(self.width, self.height),
            fps = self.fps,
            bitrate = self.bitrate,
            references = self.references.kept(),
            slices = self.subframe,
            "encoding HEVC with NVENC"
        );
    }

    /// How large pictures may be, in all.
    pub fn room(&self) -> u64 {
        u64::from(self.most.0) * u64::from(self.most.1)
    }

    /// Whether [`Encoder::reuse`] will do for this.
    pub fn fits(&self, source: &Source) -> bool {
        let (width, height) = source.size;
        self.dynamic_size && self.dynamic_bitrate && width <= self.most.0 && height <= self.most.1
    }

    /// Unmaps the input the last frame was encoded from. The texture mustn't be drawn into
    /// (or read by OpenGL) before this: call it once the frame was sent.
    ///
    /// [`Encoder::encode`] leaves that to the caller because unmapping may take long for
    /// nothing the frame needs: it was seen to take 0.2 to 0.5 ms, and while a game keeps the
    /// GPU busy, as long as one of its frames. (With driver 621.47, it takes nothing.) Sent
    /// first, the frame doesn't wait for it.
    pub fn release(&mut self) -> Result<()> {
        let mapped = mem::replace(&mut self.mapped, ptr::null_mut());
        if mapped.is_null() {
            return Ok(());
        }
        let status = unsafe { (self.api.nvEncUnmapInputResource.unwrap())(self.session, mapped) };
        self.check(status, "nvEncUnmapInputResource")
    }

    /// Lets go of what it read, until it's reused.
    pub fn rest(&mut self) -> Result<()> {
        self.release()?;
        while !self.inputs.is_empty() {
            self.forget_oldest()?;
        }
        Ok(())
    }

    /// Lets go of the texture that wasn't read for the longest time.
    fn forget_oldest(&mut self) -> Result<()> {
        let (_texture, registered) = self.inputs.remove(0);
        let status =
            unsafe { (self.api.nvEncUnregisterResource.unwrap())(self.session, registered) };
        self.check(status, "nvEncUnregisterResource")
    }

    /// Encodes something else from now on (on the same device), starting with a keyframe.
    pub fn reuse(&mut self, source: &Source, cfg: &EncoderConfig) -> Result<()> {
        self.rest()?;
        (self.width, self.height) = source.size;
        (self.fps, self.bitrate) = (cfg.fps.max(1), cfg.bitrate);
        set_rate(&mut self.config.rcParams, self.bitrate, self.fps);
        self.config.rcParams.multiPass = passes(source.size, self.fps);
        self.reconfigure(true)?;
        self.input(&source.texture)?;
        self.references = References::new(self.references.kept());
        self.qp = 51;
        self.slices = 0;
        self.request_keyframe();
        self.introduce();
        Ok(())
    }

    /// Changes the session to what its fields say; or rather, starts it again.
    fn reconfigure(&mut self, restart: bool) -> Result<()> {
        let mut params: sys::NV_ENC_RECONFIGURE_PARAMS = unsafe { mem::zeroed() };
        params.version = RECONFIGURE_PARAMS_VER;
        params.reInitEncodeParams = self.initialize_params();
        params.set_resetEncoder(restart.into());
        params.set_forceIDR(restart.into());
        let status =
            unsafe { (self.api.nvEncReconfigureEncoder.unwrap())(self.session, &mut params) };
        self.check(status, "nvEncReconfigureEncoder")
    }

    /// The time each frame's share of the bitrate is meant for.
    pub fn frame_time(&self) -> Duration {
        Duration::from_secs(1) / self.fps
    }

    /// Whether the last frame is good: encoding the same again would add nothing visible.
    pub fn is_good(&self) -> bool {
        self.qp <= GOOD_QP
    }

    /// Changes the bitrate from the next frame on, without a keyframe. Keeps the old one
    /// if the GPU can't. `max` is the most it will ever be.
    pub fn set_bitrate(&mut self, bitrate: u32, max: u32) {
        // Each change has a cost; it rises in many small steps.
        let small = bitrate > self.bitrate
            && bitrate < max
            && bitrate - self.bitrate < self.bitrate / LEAST_RISE;
        if bitrate == self.bitrate || small || !self.dynamic_bitrate {
            return;
        }
        set_rate(&mut self.config.rcParams, bitrate, self.fps);
        match self.reconfigure(false) {
            std::result::Result::Ok(()) => self.bitrate = bitrate,
            Err(e) => {
                warn!(bitrate = self.bitrate, "NVENC keeps its bitrate: {e:#}");
                self.dynamic_bitrate = false;
            }
        }
    }

    /// Makes the next frame a keyframe (for a viewer that joins or loses sync).
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    /// Stops NVENC predicting from frames `first..=last`, which viewers lost, and from
    /// what was built on them; the next frame is predicted from an older one. Returns
    /// whether that repairs the stream, or it takes a keyframe.
    pub fn invalidate(&mut self, first: u32, last: u32) -> Result<bool> {
        let Some(damaged) = self.references.lose(first, last) else {
            return Ok(false);
        };
        for id in damaged {
            let status =
                unsafe { (self.api.nvEncInvalidateRefFrames.unwrap())(self.session, id.into()) };
            self.check(status, "nvEncInvalidateRefFrames")?;
        }
        Ok(true)
    }

    /// What NVENC knows a texture as that frames are read from: it's told of each once.
    fn input(&mut self, texture: &ID3D11Texture2D) -> Result<sys::NV_ENC_REGISTERED_PTR> {
        let known = self.inputs.iter().position(|(known, _)| known == texture);
        if let Some(known) = known {
            let input = self.inputs.remove(known);
            let registered = input.1;
            self.inputs.push(input);
            return Ok(registered);
        }
        if self.inputs.len() == MOST_INPUTS {
            self.forget_oldest()?;
        }
        let mut register: sys::NV_ENC_REGISTER_RESOURCE = unsafe { mem::zeroed() };
        register.version = REGISTER_RESOURCE_VER;
        register.resourceType = sys::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
        register.resourceToRegister = texture.as_raw();
        // (It may be larger: this much of it is read.)
        register.width = self.width;
        register.height = self.height;
        register.bufferFormat = BGRA;
        register.bufferUsage = sys::NV_ENC_INPUT_IMAGE;
        let status =
            unsafe { (self.api.nvEncRegisterResource.unwrap())(self.session, &mut register) };
        self.check(status, "nvEncRegisterResource")?;
        (self.inputs).push((texture.clone(), register.registeredResource));
        Ok(register.registeredResource)
    }

    /// Encodes what `texture` has now into `out`, as frame `id` (the id the viewer will
    /// know it by). It stays mapped until [`Encoder::release`]. Where the GPU can, `out` gets each slice as it's done (see
    /// [`Out::early`]).
    ///
    /// Returns how many frames back it's predicted from (0 makes it a keyframe), see
    /// [`Header::depth`](koeyo_common::video::Header::depth), or `None` if NVENC
    /// produced no output.
    pub fn encode(
        &mut self,
        texture: &ID3D11Texture2D,
        out: &mut impl Out,
        id: u32,
    ) -> Result<Option<u8>> {
        self.release()?;
        let registered = self.input(texture)?;
        let mut map: sys::NV_ENC_MAP_INPUT_RESOURCE = unsafe { mem::zeroed() };
        map.version = MAP_INPUT_RESOURCE_VER;
        map.registeredResource = registered;
        let status = unsafe { (self.api.nvEncMapInputResource.unwrap())(self.session, &mut map) };
        self.check(status, "nvEncMapInputResource")?;
        self.mapped = map.mappedResource;

        // What it's predicted from, unless NVENC makes it a keyframe by itself.
        let expected = match self.force_keyframe {
            true => 0,
            false => self.references.depth(id),
        };
        let result = self.encode_mapped(&map, out, id, expected);
        self.frame_idx = self.frame_idx.wrapping_add(1);
        if result.is_err() {
            let _ = self.release();
        }
        let Some((keyframe, early)) = result? else {
            return Ok(None);
        };
        let depth = match keyframe {
            true => 0,
            false => self.references.depth(id),
        };
        if early && depth != expected {
            self.spoil(out);
        }
        self.references.encoded(id, keyframe);
        Ok(Some(depth))
    }

    /// Returns whether the frame is a keyframe, and whether `out` got some of it early
    /// (predicted from `depth` frames before).
    fn encode_mapped(
        &mut self,
        map: &sys::NV_ENC_MAP_INPUT_RESOURCE,
        out: &mut impl Out,
        id: u32,
        depth: u8,
    ) -> Result<Option<(bool, bool)>> {
        let mut pic: sys::NV_ENC_PIC_PARAMS = unsafe { mem::zeroed() };
        pic.version = PIC_PARAMS_VER;
        pic.inputWidth = self.width;
        pic.inputHeight = self.height;
        pic.inputPitch = self.width;
        pic.inputBuffer = map.mappedResource;
        pic.bufferFmt = map.mappedBufferFmt;
        pic.outputBitstream = self.bitstream;
        pic.pictureStruct = sys::NV_ENC_PIC_STRUCT_FRAME;
        pic.frameIdx = self.frame_idx;
        // What `nvEncInvalidateRefFrames` names frames by.
        pic.inputTimeStamp = id.into();
        if mem::take(&mut self.force_keyframe) {
            pic.encodePicFlags = sys::NV_ENC_PIC_FLAG_FORCEIDR | sys::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS;
        }

        let status = unsafe { (self.api.nvEncEncodePicture.unwrap())(self.session, &mut pic) };
        if status == sys::NV_ENC_ERR_NEED_MORE_INPUT {
            return Ok(None);
        }
        self.check(status, "nvEncEncodePicture")?;
        self.collect(out, depth).map(Some)
    }

    /// Takes the frame that's being encoded, and returns the same of it.
    fn collect(&mut self, out: &mut impl Out, depth: u8) -> Result<(bool, bool)> {
        out.frame().clear();
        let polls = self.polls();
        let (early, done) = match polls {
            true => self.hand_over(out, depth)?,
            false => (false, None),
        };
        let mut silent = false;
        let (keyframe, changed) = match done {
            Some(done) => done,
            // Synchronous mode: this blocks until the frame is encoded.
            None => {
                let asked = Instant::now();
                let mut lock = self.lock_params();
                let status =
                    unsafe { (self.api.nvEncLockBitstream.unwrap())(self.session, &mut lock) };
                self.check(status, "nvEncLockBitstream")?;
                // It was done, and wasn't seen to be. Otherwise the GPU was busy.
                silent = polls && !early && asked.elapsed() < AT_ONCE;
                let done = self.take(&lock, out.frame(), early);
                let status = unsafe {
                    (self.api.nvEncUnlockBitstream.unwrap())(self.session, self.bitstream)
                };
                self.check(status, "nvEncUnlockBitstream")?;
                done
            }
        };
        if silent {
            self.late += 1;
            if self.late == GIVE_UP {
                warn!("NVENC doesn't tell when slices are done; frames go out whole");
            }
        } else if polls {
            self.late = 0;
        }
        if changed {
            self.spoil(out);
        }
        Ok((keyframe, early))
    }

    /// Puts the frame `lock` has, all of it encoded, into `frame`, which has what went
    /// early, if anything did: however much did, the frame is what this says. Returns
    /// whether it's a keyframe, and whether what went early turned out otherwise.
    fn take(
        &mut self,
        lock: &sys::NV_ENC_LOCK_BITSTREAM,
        frame: &mut Vec<u8>,
        early: bool,
    ) -> (bool, bool) {
        let data = match lock.bitstreamBufferPtr.is_null() {
            true => &[][..],
            // SAFETY: NVENC guarantees the pointer and size until the buffer is unlocked.
            false => unsafe {
                std::slice::from_raw_parts(
                    lock.bitstreamBufferPtr as *const u8,
                    lock.bitstreamSizeInBytes as usize,
                )
            },
        };
        let changed = early && !data.starts_with(frame);
        frame.clear();
        frame.extend_from_slice(data);
        self.qp = lock.frameAvgQP;
        if self.subframe && lock.numSlices > 0 {
            self.slices = lock.numSlices;
        }
        let keyframe = matches!(
            lock.pictureType,
            sys::NV_ENC_PIC_TYPE_IDR | sys::NV_ENC_PIC_TYPE_I
        );
        (keyframe, changed)
    }

    /// What locks the output, with room for where slices start if NVENC reports that.
    fn lock_params(&mut self) -> sys::NV_ENC_LOCK_BITSTREAM {
        let mut lock: sys::NV_ENC_LOCK_BITSTREAM = unsafe { mem::zeroed() };
        lock.version = LOCK_BITSTREAM_VER;
        lock.outputBitstream = self.bitstream;
        if self.subframe {
            lock.sliceOffsets = self.slice_offsets.as_mut_ptr();
        }
        lock
    }

    /// Whether to hand frames over slice by slice: once a frame told how many slices
    /// there are, unless that didn't work out.
    fn polls(&self) -> bool {
        self.subframe && self.slices > 1 && self.late < GIVE_UP && self.spoiled < GIVE_UP
    }

    /// Hands `out` what's done of the frame being encoded, as more is, until there's only a
    /// slice to come or that takes too long; it's predicted from `depth` frames before. Returns
    /// whether `out` got any, and what [`Encoder::take`] says of the frame if it got done
    /// meanwhile: NVENC hands a finished frame over once, so it's not to be locked again.
    ///
    /// The last slice is waited for otherwise, as that ends the moment it's done: on an RTX
    /// 3070, frames are complete 0.2 to 0.4 ms sooner than when they're asked for.
    fn hand_over(&mut self, out: &mut impl Out, depth: u8) -> Result<(bool, Option<(bool, bool)>)> {
        let deadline = Instant::now() + self.frame_time() * 2;
        let (mut early, mut slices) = (false, 0);
        let pixels = f64::from(self.width) * f64::from(self.height);
        let mut pause = Duration::from_nanos((pixels * SOONEST) as u64).max(POLL_EVERY);
        loop {
            thread::sleep(pause);
            pause = POLL_EVERY;
            let mut lock = self.lock_params();
            lock.set_doNotWait(1);
            let status = unsafe { (self.api.nvEncLockBitstream.unwrap())(self.session, &mut lock) };
            let mut done = None;
            match status {
                sys::NV_ENC_SUCCESS => {
                    let mut more = false;
                    if lock.hwEncodeStatus == ENCODED {
                        done = Some(self.take(&lock, out.frame(), early));
                    } else {
                        // It grows a slice at a time (`numSlices` stays 0 until the end, on
                        // an RTX 3070 at least).
                        let len = lock.bitstreamSizeInBytes as usize;
                        let frame = out.frame();
                        more = len > frame.len() && !lock.bitstreamBufferPtr.is_null();
                        if more {
                            // SAFETY: as in `take`.
                            let data = unsafe {
                                std::slice::from_raw_parts(
                                    lock.bitstreamBufferPtr as *const u8,
                                    len,
                                )
                            };
                            let new = &data[frame.len()..];
                            slices += hevc::units(new)
                                .filter(|unit| nal::SLICES.contains(&hevc::kind(unit)))
                                .count() as u32;
                            frame.extend_from_slice(new);
                        }
                    }
                    let status = unsafe {
                        (self.api.nvEncUnlockBitstream.unwrap())(self.session, self.bitstream)
                    };
                    self.check(status, "nvEncUnlockBitstream")?;
                    if more {
                        out.early(depth);
                        early = true;
                    }
                }
                sys::NV_ENC_ERR_LOCK_BUSY => {}
                status => {
                    warn!(
                        status = status_name(status),
                        "NVENC doesn't show frames while it encodes them; they go out whole"
                    );
                    self.spoiled = GIVE_UP;
                    return Ok((early, None));
                }
            }
            if done.is_some() || slices + 1 >= self.slices || Instant::now() >= deadline {
                return Ok((early, done));
            }
        }
    }

    /// What `out` got early isn't what the frame turned out to be.
    fn spoil(&mut self, out: &mut impl Out) {
        out.spoiled();
        self.spoiled += 1;
        if self.spoiled == GIVE_UP {
            warn!("what NVENC said of frames it was encoding was wrong; they go out whole");
        }
    }

    fn check_support(&mut self) -> Result<()> {
        let mut count = 0;
        let status =
            unsafe { (self.api.nvEncGetEncodeGUIDCount.unwrap())(self.session, &mut count) };
        self.check(status, "nvEncGetEncodeGUIDCount")?;
        let mut guids = vec![guid(0, 0, 0, [0; 8]); count as usize];
        let status = unsafe {
            (self.api.nvEncGetEncodeGUIDs.unwrap())(
                self.session,
                guids.as_mut_ptr(),
                count,
                &mut count,
            )
        };
        self.check(status, "nvEncGetEncodeGUIDs")?;
        if !guids
            .iter()
            .take(count as usize)
            .any(|g| same_guid(g, &CODEC_HEVC))
        {
            bail!("this GPU's NVENC can't encode HEVC");
        }

        let (w, h) = (self.width as i32, self.height as i32);
        let (max_w, max_h) = (
            self.cap(sys::NV_ENC_CAPS_WIDTH_MAX),
            self.cap(sys::NV_ENC_CAPS_HEIGHT_MAX),
        );
        if w > max_w || h > max_h {
            bail!("{w}x{h} exceeds NVENC's HEVC limit of {max_w}x{max_h}");
        }
        self.dynamic_bitrate = self.cap(sys::NV_ENC_CAPS_SUPPORT_DYN_BITRATE_CHANGE) != 0;
        self.dynamic_size = self.cap(sys::NV_ENC_CAPS_SUPPORT_DYN_RES_CHANGE) != 0;
        if self.dynamic_size {
            let room = |side: u32, most: i32| side.next_multiple_of(ROOM).min(most as u32);
            self.most = (room(self.width, max_w), room(self.height, max_h));
        }
        if self.cap(sys::NV_ENC_CAPS_SUPPORT_REF_PIC_INVALIDATION) != 0 {
            self.references = References::new(references_kept(self.most.0, self.most.1));
        }
        self.subframe &= self.cap(sys::NV_ENC_CAPS_SUPPORT_SUBFRAME_READBACK) != 0;
        if self.subframe {
            let blocks = self.most.0.div_ceil(16) * self.most.1.div_ceil(16);
            self.slice_offsets = vec![0; blocks as usize];
        }
        Ok(())
    }

    fn initialize(&mut self, cfg: &EncoderConfig) -> Result<()> {
        let mut preset_config: sys::NV_ENC_PRESET_CONFIG = unsafe { mem::zeroed() };
        preset_config.version = PRESET_CONFIG_VER;
        preset_config.presetCfg.version = CONFIG_VER;
        let status = unsafe {
            (self.api.nvEncGetEncodePresetConfigEx.unwrap())(
                self.session,
                CODEC_HEVC,
                PRESET,
                sys::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY,
                &mut preset_config,
            )
        };
        self.check(status, "nvEncGetEncodePresetConfigEx")?;
        *self.config = preset_config.presetCfg;
        tune(&mut self.config, cfg, self.references.kept());
        self.config.rcParams.multiPass = passes((self.width, self.height), self.fps);

        let mut params = self.initialize_params();
        let mut status =
            unsafe { (self.api.nvEncInitializeEncoder.unwrap())(self.session, &mut params) };
        if status != sys::NV_ENC_SUCCESS && self.subframe {
            warn!(
                status = status_name(status),
                "NVENC won't show slices as they're done; frames go out whole"
            );
            self.subframe = false;
            let mut params = self.initialize_params();
            status =
                unsafe { (self.api.nvEncInitializeEncoder.unwrap())(self.session, &mut params) };
        }
        self.check(status, "nvEncInitializeEncoder")
    }

    /// The session's parameters, pointing at [`Encoder::config`].
    fn initialize_params(&mut self) -> sys::NV_ENC_INITIALIZE_PARAMS {
        let mut params: sys::NV_ENC_INITIALIZE_PARAMS = unsafe { mem::zeroed() };
        params.version = INITIALIZE_PARAMS_VER;
        params.encodeGUID = CODEC_HEVC;
        params.presetGUID = PRESET;
        params.tuningInfo = sys::NV_ENC_TUNING_INFO_ULTRA_LOW_LATENCY;
        params.encodeWidth = self.width;
        params.encodeHeight = self.height;
        params.darWidth = self.width;
        params.darHeight = self.height;
        (params.maxEncodeWidth, params.maxEncodeHeight) = self.most;
        params.frameRateNum = self.fps;
        params.frameRateDen = 1;
        params.enableEncodeAsync = 0;
        params.enablePTD = 1;
        // Both only work in synchronous mode.
        params.set_enableSubFrameWrite(self.subframe.into());
        params.set_reportSliceOffsets(self.subframe.into());
        params.encodeConfig = &mut *self.config;
        params
    }

    fn create_bitstream(&mut self) -> Result<()> {
        let mut bitstream: sys::NV_ENC_CREATE_BITSTREAM_BUFFER = unsafe { mem::zeroed() };
        bitstream.version = CREATE_BITSTREAM_BUFFER_VER;
        let status =
            unsafe { (self.api.nvEncCreateBitstreamBuffer.unwrap())(self.session, &mut bitstream) };
        self.check(status, "nvEncCreateBitstreamBuffer")?;
        self.bitstream = bitstream.bitstreamBuffer;
        Ok(())
    }

    fn cap(&self, cap: sys::NV_ENC_CAPS) -> i32 {
        let mut param: sys::NV_ENC_CAPS_PARAM = unsafe { mem::zeroed() };
        param.version = CAPS_PARAM_VER;
        param.capsToQuery = cap;
        let mut value = 0;
        let status = unsafe {
            (self.api.nvEncGetEncodeCaps.unwrap())(self.session, CODEC_HEVC, &mut param, &mut value)
        };
        if status == sys::NV_ENC_SUCCESS {
            value
        } else {
            0
        }
    }

    /// Turns a failed status into an error, with the driver's explanation if it has one.
    fn check(&self, status: sys::NVENCSTATUS, what: &str) -> Result<()> {
        if status == sys::NV_ENC_SUCCESS {
            return Ok(());
        }
        let detail = match self.api.nvEncGetLastErrorString {
            Some(last_error) => unsafe { last_error(self.session) },
            None => ptr::null(),
        };
        // SAFETY: NVENC returns a NUL-terminated string that lives as long as the session.
        let detail =
            (!detail.is_null()).then(|| unsafe { CStr::from_ptr(detail) }.to_string_lossy());
        match detail {
            Some(detail) if !detail.is_empty() => {
                bail!("{what} failed: {} ({detail})", status_name(status))
            }
            _ => bail!("{what} failed: {}", status_name(status)),
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: each handle is released once, and before the session that owns it.
        unsafe {
            if !self.bitstream.is_null() {
                (self.api.nvEncDestroyBitstreamBuffer.unwrap())(self.session, self.bitstream);
            }
            if !self.mapped.is_null() {
                (self.api.nvEncUnmapInputResource.unwrap())(self.session, self.mapped);
            }
            for (_, registered) in &self.inputs {
                (self.api.nvEncUnregisterResource.unwrap())(self.session, *registered);
            }
            if !self.session.is_null() {
                (self.api.nvEncDestroyEncoder.unwrap())(self.session);
            }
        }
    }
}

/// Constant bitrate with a one-frame buffer: no frame takes longer than one frame
/// interval to send, so frames never queue up behind each other.
fn set_rate(rc: &mut sys::NV_ENC_RC_PARAMS, bitrate: u32, fps: u32) {
    let vbv = bitrate / fps.max(1);
    rc.averageBitRate = bitrate;
    rc.maxBitRate = bitrate;
    rc.vbvBufferSize = vbv;
    rc.vbvInitialDelay = vbv;
}

/// See [`TWO_PASSES`].
fn passes((width, height): (u32, u32), fps: u32) -> sys::NV_ENC_MULTI_PASS {
    match u64::from(width) * u64::from(height) * u64::from(fps) <= TWO_PASSES {
        true => sys::NV_ENC_TWO_PASS_QUARTER_RESOLUTION,
        false => sys::NV_ENC_MULTI_PASS_DISABLED,
    }
}

/// Applies the low-latency settings on top of NVENC's preset defaults.
fn tune(config: &mut sys::NV_ENC_CONFIG, cfg: &EncoderConfig, references_kept: u32) {
    config.profileGUID = PROFILE_HEVC_MAIN;
    // One endless run of P-frames: no periodic keyframes, no B-frame reordering delay.
    config.gopLength = sys::NVENC_INFINITE_GOPLENGTH;
    config.frameIntervalP = 1;

    let rc = &mut config.rcParams;
    rc.rateControlMode = sys::NV_ENC_PARAMS_RC_CBR;
    set_rate(rc, cfg.bitrate, cfg.fps);
    rc.set_enableMinQP(1);
    rc.minQP = sys::NV_ENC_QP {
        qpInterP: FINEST_QP,
        qpInterB: FINEST_QP,
        qpIntra: FINEST_QP,
    };
    rc.set_enableLookahead(0);
    rc.set_zeroReorderDelay(1);

    // SAFETY: the HEVC member of the union is the one an HEVC session reads.
    let hevc = unsafe { &mut config.encodeCodecConfig.hevcConfig };
    hevc.idrPeriod = sys::NVENC_INFINITE_GOPLENGTH;
    hevc.set_chromaFormatIDC(1);
    // Parameter sets travel with every keyframe, so any keyframe is a valid start.
    hevc.set_repeatSPSPPS(1);
    hevc.sliceMode = 3;
    hevc.sliceModeData = SLICES;
    if references_kept > 0 {
        // Keep older frames around to predict from after the newer ones are lost.
        hevc.maxNumRefFramesInDPB = references_kept;
    }

    // Tells the decoder how to turn YUV back into the captured RGB. NVENC converts RGB
    // input itself, with BT.601 limited-range coefficients (measured on an RTX 3070, and
    // what FFmpeg's NVENC wrapper signals for RGB input); the API can't choose others.
    let vui = &mut hevc.hevcVUIParameters;
    vui.videoSignalTypePresentFlag = 1;
    vui.videoFormat = sys::NV_ENC_VUI_VIDEO_FORMAT_UNSPECIFIED;
    vui.videoFullRangeFlag = 0;
    vui.colourDescriptionPresentFlag = 1;
    vui.colourPrimaries = sys::NV_ENC_VUI_COLOR_PRIMARIES_BT709;
    vui.transferCharacteristics = sys::NV_ENC_VUI_TRANSFER_CHARACTERISTIC_SRGB;
    vui.colourMatrix = sys::NV_ENC_VUI_MATRIX_COEFFS_BT470BG;
}
