//! Draws pictures on a [`Canvas`].

use super::{Area, Canvas, Child, Place, wayland::Native};
use crate::{
    kinds::sources::Thumbnail,
    linux::{
        decoder::{Picture, Planes},
        egl::{Context, Current, For, Window, gl},
        gpu::Gpu,
    },
    lock,
};
use anyhow::Result;
use std::{
    ffi::{c_int, c_uint},
    ptr,
    sync::{Arc, Weak},
};

/// How large a small picture of what shows is at most.
const LOOK_SIZE: Area = Area {
    x: 0,
    y: 0,
    width: 480,
    height: 480,
};

/// Draws pictures on a [`Canvas`].
pub struct Painter {
    canvas: Canvas,
    /// (Goes before what it's drawn to, and what it's drawn with.)
    window: Option<Window>,
    /// What Wayland calls that.
    native: Option<Native>,
    context: Context,
    video: Video,
    hole: Hole,
    /// Pictures' textures, as long as there are pictures.
    planes: Vec<(Weak<Planes>, [c_uint; 2])>,
    shown: Option<Shown>,
}

/// The picture that was drawn last.
struct Shown {
    planes: Arc<Planes>,
    size: (u32, u32),
    color: crate::hevc::Color,
}

/// The shader for pictures, and where it has what.
struct Video {
    program: c_uint,
    rgb: c_int,
    size: c_int,
    room: c_int,
    reach: c_int,
    taps: c_int,
    shift: c_int,
    upright: c_int,
    /// Its textures.
    luma: c_int,
    chroma: c_int,
}

/// The same, for what's cut out.
struct Hole {
    program: c_uint,
    size: c_int,
    radius: c_int,
}

impl Painter {
    /// Does what takes longest for the first one: loading OpenGL.
    pub fn prepare() {
        let _ = crate::linux::egl::prepare(); // whoever needs it hears what's wrong
    }

    /// (`gpu` is one of [`Canvas::gpus`].)
    pub fn new(gpu: &Gpu, canvas: &Canvas) -> Result<Self> {
        canvas.take();
        let made = Self::on(gpu, canvas);
        if made.is_err() {
            canvas.leave();
        }
        made
    }

    fn on(gpu: &Gpu, canvas: &Canvas) -> Result<Self> {
        let windows = match &canvas.0.child {
            Child::Wayland(_) => For::Windows,
            Child::X11(child) => For::X11Windows(child.visual as c_int),
        };
        let context = Context::new(&gpu.display, windows)?;
        // SAFETY: it's what this kind of window is drawn to by, and lasts longer: the window as
        // long as the canvas, and what Wayland calls it as said above.
        let (window, native) = match &canvas.0.child {
            Child::Wayland(child) => {
                let native = Native::new(&child.surface)?;
                (unsafe { context.window(native.as_ptr()) }?, Some(native))
            }
            Child::X11(child) => {
                let number = ptr::without_provenance_mut(child.window as usize);
                (unsafe { context.window(number) }?, None)
            }
        };
        let gl = context.enter(Some(&window))?;
        tracing::debug!(gpu = gl.renderer(), "pictures are drawn");
        let (video, hole) = (Video::new(&gl)?, Hole::new(&gl)?);
        drop(gl);
        Ok(Self {
            canvas: canvas.clone(),
            window: Some(window),
            native,
            context,
            video,
            hole,
            planes: Vec::new(),
            shown: None,
        })
    }

    /// Shows a picture. Its texture must stay as it is until the next.
    pub fn paint(&mut self, picture: &Picture) -> Result<()> {
        self.shown = Some(Shown {
            planes: picture.texture.clone(),
            size: picture.size,
            color: picture.color,
        });
        self.repaint()
    }

    /// Shows the last one again, as the window is now.
    pub fn repaint(&mut self) -> Result<()> {
        let (Some(shown), Some(window)) = (&self.shown, &self.window) else {
            return Ok(());
        };
        let place = *lock(&self.canvas.0.place);
        if !place.is_shown {
            return Ok(());
        }
        if let Some(native) = &self.native {
            native.resize(place.size);
        }
        let gl = self.context.enter(Some(window))?;
        let textures = textures(&gl, &mut self.planes, &shown.planes)?;
        let Area {
            x,
            y,
            width,
            height,
        } = up(&place, place.picture);
        let size = (width.max(1) as u32, height.max(1) as u32);
        unsafe {
            (gl.glBindFramebuffer)(gl::FRAMEBUFFER, 0);
            (gl.glDisable)(gl::SCISSOR_TEST);
            (gl.glClearColor)(0.0, 0.0, 0.0, 0.0);
            (gl.glClear)(gl::COLOR_BUFFER_BIT);
            let seen = up(&place, place.seen);
            (gl.glEnable)(gl::SCISSOR_TEST);
            (gl.glScissor)(seen.x, seen.y, seen.width.max(0), seen.height.max(0));
            (gl.glClearColor)(0.0, 0.0, 0.0, 1.0);
            (gl.glClear)(gl::COLOR_BUFFER_BIT);
        }
        self.video.tell(&gl, shown, textures, size, false);
        gl.draw(0, (x, y), size);
        if let Some((hole, corner)) = place.hole {
            self.hole.cut(&gl, up(&place, hole), corner);
        }
        gl.check("drawing the picture")?;
        // If it's elsewhere by now, or gone, there's something to do about that already.
        let now = lock(&self.canvas.0.place);
        if now.is_shown {
            if let Child::Wayland(child) = &self.canvas.0.child {
                child.shows(&place);
            }
            window.show()?;
        }
        Ok(())
    }

    /// A small picture of what was shown last, if anything was.
    pub fn look(&mut self) -> Result<Option<Thumbnail>> {
        let Some(shown) = &self.shown else {
            return Ok(None);
        };
        let fit = LOOK_SIZE.fit(shown.size);
        let size = (fit.width.max(1) as u32, fit.height.max(1) as u32);
        let gl = self.context.enter(None)?;
        let textures = textures(&gl, &mut self.planes, &shown.planes)?;
        let texture = gl.texture(gl::RGBA8, size, gl::NEAREST)?;
        let target = gl.target(texture);
        let pixels = target.and_then(|target| {
            unsafe { (gl.glDisable)(gl::SCISSOR_TEST) };
            // (What's read starts at the bottom.)
            self.video.tell(&gl, shown, textures, size, true);
            gl.draw(target, (0, 0), size);
            let pixels = gl.read(target, size, gl::RGBA);
            gl.forget_target(target);
            pixels
        });
        gl.forget(texture);
        let pixels = pixels?;
        Ok(Some(Thumbnail { pixels, size }))
    }
}

impl Drop for Painter {
    fn drop(&mut self) {
        // The next one may only draw there once these are gone.
        self.window = None;
        self.native = None;
        self.canvas.leave();
    }
}

/// The same area as OpenGL has it, which counts from the bottom.
const fn up(place: &Place, area: Area) -> Area {
    Area {
        y: place.size.1 as i32 - area.y - area.height,
        ..area
    }
}

/// The textures that a picture is in.
fn textures(
    gl: &Current,
    known: &mut Vec<(Weak<Planes>, [c_uint; 2])>,
    planes: &Arc<Planes>,
) -> Result<[c_uint; 2]> {
    known.retain(|(planes, textures)| {
        let is_there = planes.strong_count() > 0;
        if !is_there {
            textures.iter().for_each(|texture| gl.forget(*texture));
        }
        is_there
    });
    let there = known
        .iter()
        .find(|(it, _)| ptr::eq(it.as_ptr(), Arc::as_ptr(planes)));
    if let Some((_, textures)) = there {
        return Ok(*textures);
    }
    let [luma, chroma] = &planes.images;
    let luma = gl.texture_of(luma, gl::NEAREST)?;
    let chroma = gl
        .texture_of(chroma, gl::LINEAR)
        .inspect_err(|_| gl.forget(luma))?;
    known.push((Arc::downgrade(planes), [luma, chroma]));
    Ok([luma, chroma])
}

impl Video {
    fn new(gl: &Current) -> Result<Self> {
        let program = gl.program(include_str!("video.glsl"))?;
        let find = |name| gl.variable(program, name);
        Ok(Self {
            program,
            rgb: find(c"rgb"),
            size: find(c"size"),
            room: find(c"room"),
            reach: find(c"reach"),
            taps: find(c"taps"),
            shift: find(c"shift"),
            upright: find(c"upright"),
            luma: find(c"luma"),
            chroma: find(c"chroma"),
        })
    }

    /// Tells the shader all it needs to show a picture in that size.
    fn tell(
        &self,
        gl: &Current,
        shown: &Shown,
        textures: [c_uint; 2],
        to: (u32, u32),
        upright: bool,
    ) {
        /// The filter reaches this many times as far as usual at most: pictures that are
        /// shrunk more than that lose some detail.
        const MOST: f32 = 4.0;
        let reach = |from: u32, to: u32| (from as f32 / to as f32).clamp(1.0, MOST);
        let (size, room) = (shown.size, shown.planes.room);
        let (across, down) = (reach(size.0, to.0), reach(size.1, to.1));
        // Without the outermost texels where they weigh next to nothing.
        let taps = 2 * (2.0 * across.max(down) - 0.2).ceil() as c_int;
        let rgb = shown.color.to_rgb();
        unsafe {
            (gl.glUseProgram)(self.program);
            (gl.glUniform4fv)(self.rgb, 3, rgb.as_ptr().cast());
            (gl.glUniform2f)(self.size, size.0 as f32, size.1 as f32);
            (gl.glUniform2f)(self.room, room.0 as f32, room.1 as f32);
            (gl.glUniform2f)(self.reach, across, down);
            (gl.glUniform1i)(self.taps, if size == to { 0 } else { taps });
            // Encoders give the left one of two pixels three times the right one's weight: what
            // they make of them belongs a quarter of a pixel left of their middle.
            (gl.glUniform1f)(self.shift, 0.125);
            (gl.glUniform1i)(self.upright, upright.into());
            (gl.glUniform1i)(self.luma, 0);
            (gl.glUniform1i)(self.chroma, 1);
        }
        gl.bind(0, textures[0]);
        gl.bind(1, textures[1]);
    }
}

impl Hole {
    fn new(gl: &Current) -> Result<Self> {
        let program = gl.program(include_str!("hole.glsl"))?;
        Ok(Self {
            program,
            size: gl.variable(program, c"size"),
            radius: gl.variable(program, c"radius"),
        })
    }

    fn cut(&self, gl: &Current, hole: Area, corner: i32) {
        let (width, height) = (hole.width.max(1), hole.height.max(1));
        let radius = corner.clamp(0, width.min(height) / 2);
        unsafe {
            (gl.glUseProgram)(self.program);
            (gl.glUniform2f)(self.size, width as f32, height as f32);
            (gl.glUniform1f)(self.radius, radius as f32);
            (gl.glEnable)(gl::BLEND);
            (gl.glBlendFunc)(gl::ZERO, gl::SRC_ALPHA);
        }
        gl.draw(0, (hole.x, hole.y), (width as u32, height as u32));
        unsafe { (gl.glDisable)(gl::BLEND) };
    }
}
