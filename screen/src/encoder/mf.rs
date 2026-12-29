//! The encoders in Intel's and AMD's GPUs, through Media Foundation, where their drivers offer
//! them to Windows.
//!
//! They can't be told to leave out any picture that got lost, as NVENC can. But they keep some
//! pictures for longer when told to, and go back to one of those when told to.

use super::{EncoderConfig, LEAST_RISE, MOST_INPUTS, Out, Source, references::References};
use crate::{gpu::Gpu, start_com};
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    mem::ManuallyDrop,
    ptr, slice,
    sync::OnceLock,
    thread,
    time::{Duration, Instant},
};
use tracing::{debug, info};
use windows::{
    Win32::{
        Foundation::RECT,
        Graphics::{Direct3D11::*, Dxgi::Common::DXGI_FORMAT_NV12, Dxgi::IDXGIDevice},
        Media::MediaFoundation::*,
        System::Com::CoTaskMemFree,
    },
    core::{GUID, Interface},
};

/// How long the encoder gets to take a picture.
const PATIENCE: Duration = Duration::from_secs(2);

/// It may leave out a picture without saying so. It did if it asks for the next, and this much
/// later, there's none.
const LEFT_OUT: Duration = Duration::from_millis(100);

/// How often to look whether it's done.
const POLL_EVERY: Duration = Duration::from_micros(100);

/// How many pictures are kept to go back to.
const KEPT: usize = 2;

/// Every so many pictures, one is kept. So for this many, there's one from before them: losses
/// are told of sooner than that.
const KEEP_EVERY: u32 = 8;

/// Loads Media Foundation, once.
pub fn start() -> Result<()> {
    static STARTED: OnceLock<windows::core::Result<()>> = OnceLock::new();
    start_com()?;
    let started = STARTED.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) });
    started.clone().context("starting Media Foundation")
}

/// One encoding session of an HEVC stream.
pub struct Encoder {
    gpu: Gpu,
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    converter: Converter,
    size: (u32, u32),
    fps: u32,
    bitrate: u32,
    /// The most bitrate it's set up for: up to that, it takes another without starting over.
    most: u32,
    /// Whether it starts over with the next picture anyway.
    fresh: bool,
    /// Whether its buffer is a bit larger than it has to be (see [`Encoder::start_afresh`]).
    wider: bool,
    /// How many pictures it asked for, and how many it has for us.
    wants: u32,
    has: u32,
    count: i64,
    force_keyframe: bool,
    references: References,
    /// The pictures it keeps for longer, if it can: by place.
    kept: Option<[Option<u32>; KEPT]>,
    /// The place of the one to go back to with the next picture.
    back_to: Option<usize>,
    /// The parameters that go with keyframes, in case it doesn't send them along.
    parameters: Vec<u8>,
    /// Kept for as long as the encoder is.
    _manager: IMFDXGIDeviceManager,
}

// SAFETY: it may be used from any thread, though one at a time, which `&mut self` sees to.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(source: &Source, cfg: &EncoderConfig) -> Result<Self> {
        start()?;
        let gpu = &source.gpu;
        let (transform, name) = find(gpu)?;
        let attributes = unsafe { transform.GetAttributes()? };
        let (mut manager, mut token) = (None, 0);
        unsafe {
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        }
        let manager = manager.context("there's no device manager")?;
        unsafe {
            manager.ResetDevice(&gpu.device, token)?;
            let manager = manager.as_raw() as usize;
            (transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager))
                .context("the encoder doesn't take textures")?;
        }

        let fps = cfg.fps.max(1);
        let codec: ICodecAPI = transform.cast()?;
        let keeps = configure(&codec, source.size, cfg.bitrate, fps);
        unsafe {
            let coded = media_type(&MFVideoFormat_HEVC, source.size, fps)?;
            coded.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate)?;
            let main = eAVEncH265VProfile_Main_420_8.0 as u32;
            coded.SetUINT32(&MF_MT_MPEG2_PROFILE, main)?;
            (transform.SetOutputType(0, &coded, 0)).context("it doesn't encode such pictures")?;
            let plain = media_type(&MFVideoFormat_NV12, source.size, fps)?;
            (transform.SetInputType(0, &plain, 0)).context("it doesn't take such pictures")?;
            transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        }
        info!(
            encoder = name,
            size = ?source.size,
            fps,
            bitrate = cfg.bitrate,
            keeps,
            "encoding HEVC with Media Foundation"
        );
        Ok(Self {
            gpu: gpu.clone(),
            events: transform.cast()?,
            codec,
            converter: Converter::new(source)?,
            transform,
            size: source.size,
            fps,
            bitrate: cfg.bitrate,
            most: cfg.bitrate,
            fresh: true,
            wider: false,
            wants: 0,
            has: 0,
            count: 0,
            force_keyframe: false,
            references: References::new(0),
            kept: keeps.then_some([None; KEPT]),
            back_to: None,
            parameters: Vec::new(),
            _manager: manager,
        })
    }

    pub fn room(&self) -> u64 {
        u64::from(self.size.0) * u64::from(self.size.1)
    }

    pub fn fits(&self, source: &Source) -> bool {
        (self.size, &self.gpu.device) == (source.size, &source.gpu.device)
    }

    pub fn rest(&mut self) -> Result<()> {
        self.converter.inputs.clear();
        Ok(())
    }

    pub fn reuse(&mut self, source: &Source, cfg: &EncoderConfig) -> Result<()> {
        ensure!(self.fits(source), "the encoder is for another size");
        self.converter.read(&source.texture)?;
        self.wake();
        match cfg.bitrate == self.most {
            true => self.set_bitrate(cfg.bitrate, cfg.bitrate),
            false => self.set_most(cfg.bitrate),
        }
        self.request_keyframe();
        Ok(())
    }

    /// Gives the GPU something to do, before the encoder is told of another bitrate. If it had
    /// nothing to do for a second or two, Intel's driver often takes half a second more for
    /// that, or for the next picture.
    fn wake(&mut self) {
        match self.converter.convert() {
            Ok(_) => unsafe { self.gpu.context.Flush() },
            Err(e) => debug!("the GPU may be asleep: {e:#}"),
        }
    }

    /// Sets it up for that bitrate, and for less later. It starts over, with a keyframe.
    fn set_most(&mut self, bitrate: u32) {
        (self.bitrate, self.most) = (bitrate, bitrate);
        (self.fresh, self.wider) = (true, false);
        set_rate(&self.codec, self.size, bitrate, self.fps);
    }

    /// Has it start over for a keyframe, which takes another size of its buffer. When only asked
    /// for one, Intel's makes it as fine as the pictures before, and so several times as large.
    /// If that's too much for the buffer, it leaves it out, and takes no more pictures at all.
    fn start_afresh(&mut self) {
        self.wake();
        self.wider = !self.wider;
        let room = buffer(self.size, self.most, self.fps);
        // (Much less may be rounded away.)
        let more = if self.wider {
            (room / 16).max(16_000)
        } else {
            0
        };
        if let Err(e) = self.set(&CODECAPI_AVEncCommonBufferSize, room + more) {
            debug!("the encoder keeps its buffer: {e:#}");
        }
    }

    pub fn frame_time(&self) -> Duration {
        Duration::from_secs(1) / self.fps
    }

    /// Whether a picture that had so many bits per pixel by now is good. (What Intel's encoder
    /// says of how coarse they are has nothing to do with it.)
    pub fn is_good(&self, spent: f64) -> bool {
        // Pages of text are by then, from 45 dB on.
        spent >= 2.0
    }

    pub fn set_bitrate(&mut self, bitrate: u32, max: u32) {
        let small = bitrate > self.bitrate
            && bitrate < max
            && bitrate - self.bitrate < self.bitrate / LEAST_RISE;
        if bitrate == self.bitrate || small {
            return;
        }
        self.wake();
        if bitrate > self.most {
            self.set_most(bitrate.max(max));
        }
        // Only this one: with another maximum or buffer, Intel's starts over, and the next
        // picture is a keyframe that takes ten times as long.
        self.bitrate = bitrate;
        if let Err(e) = self.set(&CODECAPI_AVEncCommonMeanBitRate, bitrate) {
            debug!("the encoder keeps its bitrate: {e:#}");
        }
    }

    pub const fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    pub fn invalidate(&mut self, first: u32, last: u32) -> Result<bool> {
        let Some(kept) = &self.kept else {
            return Ok(self.references.is_repaired(first, last));
        };
        let ids: Vec<_> = kept.iter().flatten().copied().collect();
        Ok(match self.references.go_back(first, last, &ids) {
            None => false,
            Some(None) => true,
            Some(Some(id)) => {
                self.back_to = kept.iter().position(|kept| *kept == Some(id));
                true
            }
        })
    }

    pub fn encode(
        &mut self,
        texture: &ID3D11Texture2D,
        out: &mut impl Out,
        id: u32,
    ) -> Result<Option<u8>> {
        self.converter.read(texture)?;
        let texture = self.converter.convert()?;
        let ready = self.wait(PATIENCE, |encoder| encoder.wants > 0)?;
        ensure!(ready, "the encoder takes no more pictures");
        let forced = std::mem::take(&mut self.force_keyframe);
        let back_to = self.back_to.take().filter(|_| !forced);
        let keyframe_next = forced || self.count == 0;
        if forced && !self.fresh {
            self.start_afresh();
        }
        self.fresh = false;
        if forced {
            self.set(&CODECAPI_AVEncVideoForceKeyFrame, 1)?;
        }
        if let Some(place) = back_to {
            // From then on, nothing else from before this one is used either.
            self.set(&CODECAPI_AVEncVideoUseLTRFrame, 1 << 16 | 1 << place)?;
        }
        // (Keyframes are kept without being told to, in the first place.)
        let keep = match &self.kept {
            Some(kept) if !keyframe_next => {
                let newest = kept.iter().flatten().copied();
                let newest = newest.min_by_key(|kept| id.wrapping_sub(*kept));
                let due = newest.is_none_or(|newest| id.wrapping_sub(newest) >= KEEP_EVERY);
                let oldest = (0..KEPT).max_by_key(|&place| {
                    kept[place].map_or(u32::MAX, |kept| id.wrapping_sub(kept))
                });
                // Not instead of the one that's gone back to.
                oldest.filter(|place| due && Some(*place) != back_to)
            }
            _ => None,
        };
        if let Some(place) = keep {
            self.set(&CODECAPI_AVEncVideoMarkLTRFrame, place as u32)?;
        }

        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, &texture, 0, false)?;
            let room = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
            buffer.SetCurrentLength(room)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let duration = 10_000_000 / i64::from(self.fps);
            sample.SetSampleTime(self.count * duration)?;
            sample.SetSampleDuration(duration)?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        self.wants -= 1;
        self.count += 1;
        // (A GPU that was asleep needs half a second.)
        self.wait(PATIENCE, |encoder| encoder.has > 0 || encoder.wants > 0)?;
        let sample = match self.wait(LEFT_OUT, |encoder| encoder.has > 0)? {
            true => self.take()?,
            false => None,
        };
        let Some(sample) = sample else {
            self.start_over()?;
            return Ok(None);
        };
        let keyframe = unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) };
        let keyframe = keyframe.is_ok_and(|clean| clean != 0);
        self.read(&sample, out.frame(), keyframe)?;

        if let Some(kept) = &mut self.kept {
            if keyframe {
                *kept = [None; KEPT];
                kept[0] = Some(id);
            } else if let Some(place) = keep {
                kept[place] = Some(id);
            }
        }
        let depth = match keyframe {
            true => 0,
            false => self.references.depth(id),
        };
        self.references.encoded(id, keyframe);
        Ok(Some(depth))
    }

    /// Begins anew, without what was left out.
    fn start_over(&mut self) -> Result<()> {
        debug!("the encoder left out a picture");
        let ask = |message| unsafe { self.transform.ProcessMessage(message, 0) };
        ask(MFT_MESSAGE_COMMAND_FLUSH)?;
        while unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) }.is_ok() {}
        ask(MFT_MESSAGE_NOTIFY_START_OF_STREAM)?;
        (self.wants, self.has) = (0, 0);
        self.request_keyframe();
        Ok(())
    }

    /// Waits until the encoder is so far. `false` if that takes longer than `patience`.
    fn wait(&mut self, patience: Duration, is_so_far: impl Fn(&Self) -> bool) -> Result<bool> {
        let deadline = Instant::now() + patience;
        while !is_so_far(self) {
            match unsafe { self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => {
                    unsafe { event.GetStatus()?.ok().context("encoding")? };
                    let kind = MF_EVENT_TYPE(unsafe { event.GetType()? } as i32);
                    self.wants += u32::from(kind == METransformNeedInput);
                    self.has += u32::from(kind == METransformHaveOutput);
                }
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => {
                    if Instant::now() >= deadline {
                        return Ok(false);
                    }
                    thread::sleep(POLL_EVERY);
                }
                Err(e) => return Err(e).context("encoding"),
            }
        }
        Ok(true)
    }

    /// Takes what it has for us. The first time, that may be only how it's going to be.
    fn take(&mut self) -> Result<Option<IMFSample>> {
        self.has -= 1;
        let mut output = [MFT_OUTPUT_DATA_BUFFER::default()];
        let mut status = 0;
        let result = unsafe { self.transform.ProcessOutput(0, &mut output, &mut status) };
        let [output] = output;
        let sample = ManuallyDrop::into_inner(output.pSample);
        drop(ManuallyDrop::into_inner(output.pEvents));
        match result {
            Ok(()) => Ok(sample),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let coded = unsafe { self.transform.GetOutputAvailableType(0, 0)? };
                unsafe { self.transform.SetOutputType(0, &coded, 0)? };
                match self.wait(LEFT_OUT, |encoder| encoder.has > 0)? {
                    true => self.take(),
                    false => Ok(None),
                }
            }
            Err(e) => Err(e).context("encoding"),
        }
    }

    /// Reads the picture, with the parameters it takes to start with it.
    fn read(&mut self, sample: &IMFSample, to: &mut Vec<u8>, keyframe: bool) -> Result<()> {
        to.clear();
        unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let (mut data, mut len) = (ptr::null_mut(), 0);
            buffer.Lock(&mut data, None, Some(&mut len))?;
            // SAFETY: that's how long it is, until it's unlocked.
            let data = slice::from_raw_parts(data, len as usize);
            if keyframe && !has_parameters(data) {
                if self.parameters.is_empty() {
                    self.parameters = self.find_parameters()?;
                }
                to.extend_from_slice(&self.parameters);
            }
            // It may be filled up with zeros, to keep to the bitrate.
            let end = data.iter().rposition(|&byte| byte != 0);
            to.extend_from_slice(&data[..end.map_or(0, |end| end + 1)]);
            buffer.Unlock()?;
        }
        Ok(())
    }

    fn find_parameters(&self) -> Result<Vec<u8>> {
        unsafe {
            let coded = self.transform.GetOutputCurrentType(0)?;
            let header = &MF_MT_MPEG_SEQUENCE_HEADER;
            let len = (coded.GetBlobSize(header)).context("the encoder tells no parameters")?;
            let mut parameters = vec![0; len as usize];
            coded.GetBlob(header, &mut parameters, None)?;
            Ok(parameters)
        }
    }

    fn set(&self, what: &GUID, value: u32) -> Result<()> {
        unsafe { self.codec.SetValue(what, &value.into()) }.context("telling the encoder")
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.transform).ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = (self.transform).ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

/// Whether a picture comes with a sequence parameter set.
fn has_parameters(data: &[u8]) -> bool {
    const SPS: u8 = 33;
    // It would be near the start.
    let start = &data[..data.len().min(512)];
    start
        .windows(4)
        .any(|w| w[..3] == [0, 0, 1] && w[3] >> 1 & 0x3f == SPS)
}

/// The GPU's own encoder, and what it's called.
fn find(gpu: &Gpu) -> Result<(IMFTransform, String)> {
    let hevc = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_HEVC,
    };
    let flags = MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0;
    let mut found = Vec::new();
    unsafe {
        let device: IDXGIDevice = gpu.device.cast()?;
        let luid = device.GetAdapter()?.GetDesc()?.AdapterLuid;
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("there are no attributes")?;
        // SAFETY: it's plain numbers.
        let luid = slice::from_raw_parts((&raw const luid).cast::<u8>(), size_of_val(&luid));
        attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, luid)?;
        let (mut list, mut count) = (ptr::null_mut(), 0);
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG(flags),
            None,
            Some(&hevc),
            &attributes,
            &mut list,
            &mut count,
        )?;
        for i in 0..count as usize {
            found.extend(list.add(i).read());
        }
        CoTaskMemFree(Some(list.cast()));
    }
    for encoder in found {
        let name = name(&encoder).unwrap_or_default();
        match unsafe { encoder.ActivateObject::<IMFTransform>() } {
            Ok(transform) => return Ok((transform, name)),
            Err(e) => debug!(name, "the encoder can't be used: {e}"),
        }
    }
    bail!("the GPU ({}) has no HEVC encoder", gpu.name)
}

fn name(encoder: &IMFActivate) -> Result<String> {
    let (mut name, mut len) = (windows::core::PWSTR::null(), 0);
    unsafe {
        encoder.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len)?;
        let owned = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        Ok(owned?)
    }
}

/// Sees to the least delay. What an encoder doesn't know, it does without. Returns whether it
/// keeps pictures to go back to.
fn configure(codec: &ICodecAPI, size: (u32, u32), bitrate: u32, fps: u32) -> bool {
    let set = |what: &GUID, value: u32| {
        let result = unsafe { codec.SetValue(what, &value.into()) };
        if let Err(e) = &result {
            debug!("the encoder doesn't take {what:?} = {value}: {e}");
        }
        result.is_ok()
    };
    let _ = unsafe { codec.SetValue(&CODECAPI_AVLowLatencyMode, &true.into()) };
    // (With a constant bitrate, Intel's takes no other one later, though it says it does.)
    set(
        &CODECAPI_AVEncCommonRateControlMode,
        eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
    );
    set_rate(codec, size, bitrate, fps);
    // No keyframes unless asked for, and none that wait for later ones.
    set(&CODECAPI_AVEncMPVGOPSize, u32::MAX);
    set(&CODECAPI_AVEncMPVDefaultBPictureCount, 0);
    // The fastest. (On Intel's UHD 770, a picture of 2560x1440 takes 7.5 ms with this, and 10
    // with what's usual.)
    set(&CODECAPI_AVEncCommonQualityVsSpeed, 0);
    // Those that are kept are only used when told to.
    set(&CODECAPI_AVEncVideoLTRBufferControl, 1 << 16 | KEPT as u32)
}

/// How many bits pictures may take at once.
fn buffer((width, height): (u32, u32), bitrate: u32, fps: u32) -> u32 {
    /// As much as goes in the time of so many pictures. With NVENC it's one, but Intel's encoder
    /// leaves pictures out when that's all.
    const BUFFERED: u32 = 3;
    /// One bit for so many pixels, at least: the coarsest keyframe takes up to three times that,
    /// and is left out too if the buffer is much smaller.
    const PIXELS: u32 = 8;
    (bitrate / fps * BUFFERED).max(width * height / PIXELS)
}

fn set_rate(codec: &ICodecAPI, size: (u32, u32), bitrate: u32, fps: u32) {
    // The buffer comes first: in another order, Intel's starts over up to three times.
    let rates = [
        (CODECAPI_AVEncCommonBufferSize, buffer(size, bitrate, fps)),
        (CODECAPI_AVEncCommonMeanBitRate, bitrate),
        (CODECAPI_AVEncCommonMaxBitRate, bitrate),
    ];
    for (what, value) in rates {
        if let Err(e) = unsafe { codec.SetValue(&what, &value.into()) } {
            debug!("the encoder doesn't take {what:?} = {value}: {e}");
        }
    }
}

fn media_type(format: &GUID, size: (u32, u32), fps: u32) -> Result<IMFMediaType> {
    let pair = |(a, b): (u32, u32)| u64::from(a) << 32 | u64::from(b);
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, format)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(size))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair((fps, 1)))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair((1, 1)))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        // What `Converter` makes, which is what NVENC does too.
        kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT601.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_sRGB.0 as u32)?;
        Ok(kind)
    }
}

/// Makes NV12, which encoders take, from what's captured.
struct Converter {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    processors: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// The textures it read. The last one comes last.
    inputs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>,
    /// Taken in turns, as the encoder may still read the last one.
    to: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

impl Converter {
    fn new(source: &Source) -> Result<Self> {
        let (width, height) = source.size;
        let device: ID3D11VideoDevice = source.gpu.device.cast()?;
        let context: ID3D11VideoContext = source.gpu.context.cast()?;
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputWidth: width,
            InputHeight: height,
            OutputWidth: width,
            OutputHeight: height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            ..Default::default()
        };
        let (processors, processor) = unsafe {
            let processors = device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = device.CreateVideoProcessor(&processors, 0)?;
            // Whole and as it is, to BT.601 from 16 to 235.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let full = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &full);
            const LIMITED: u32 = 1 << 4;
            let limited = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: LIMITED };
            context.VideoProcessorSetOutputColorSpace(&processor, &limited);
            // (Textures may be larger.)
            let whole = RECT {
                right: width as i32,
                bottom: height as i32,
                ..Default::default()
            };
            context.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&whole));
            (processors, processor)
        };
        let desc = crate::gpu::texture_desc(
            DXGI_FORMAT_NV12,
            source.size,
            (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
        );
        let mut to = Vec::new();
        for _ in 0..3 {
            let texture = source.gpu.texture_for(&desc, None)?;
            let desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            unsafe {
                device.CreateVideoProcessorOutputView(
                    &texture,
                    &processors,
                    &desc,
                    Some(&mut view),
                )?;
            }
            to.push((texture, view.context("there's no output")?));
        }
        let mut converter = Self {
            device,
            context,
            processors,
            processor,
            inputs: Vec::new(),
            to,
            next: 0,
        };
        converter.read(&source.texture)?;
        Ok(converter)
    }

    /// Reads that from now on.
    fn read(&mut self, texture: &ID3D11Texture2D) -> Result<()> {
        let known = self.inputs.iter().position(|(known, _)| known == texture);
        if let Some(known) = known {
            let input = self.inputs.remove(known);
            self.inputs.push(input);
            return Ok(());
        }
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        let mut view = None;
        unsafe {
            let view = Some(&raw mut view);
            (self.device).CreateVideoProcessorInputView(texture, &self.processors, &desc, view)?;
        }
        if self.inputs.len() == MOST_INPUTS {
            self.inputs.remove(0);
        }
        let view = view.context("there's no input")?;
        self.inputs.push((texture.clone(), view));
        Ok(())
    }

    /// What it read last, as the encoder takes it.
    fn convert(&mut self) -> Result<ID3D11Texture2D> {
        let (_, from) = self.inputs.last().context("there's nothing to encode")?;
        let (texture, view) = &self.to[self.next];
        self.next = (self.next + 1) % self.to.len();
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(Some(from.clone())),
            ..Default::default()
        };
        let result = unsafe {
            let streams = slice::from_ref(&stream);
            (self.context).VideoProcessorBlt(&self.processor, view, 0, streams)
        };
        // SAFETY: it isn't used after this.
        unsafe { ManuallyDrop::drop(&mut stream.pInputSurface) };
        result.context("converting the picture")?;
        Ok(texture.clone())
    }
}
