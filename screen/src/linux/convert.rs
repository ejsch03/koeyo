//! Makes of captured pictures what encoders take, and smaller ones of large ones on the way.

use super::{
    egl::{Context, Current, Display, For, Image, gl},
    gpu::Texture,
    va::Surface,
};
use crate::encoder::MOST_INPUTS;
use anyhow::Result;
use std::{ffi::c_int, sync::Arc};

/// Draws to what encoders read.
pub struct Converter {
    context: Context,
    convert: Convert,
    scale: Scale,
    /// Textures that were read, the last one at the end.
    inputs: Vec<(Arc<Image>, u32)>,
    /// What a scaled picture is drawn to on the way, and for which sizes.
    smaller: Option<Smaller>,
}

/// The program that `convert.glsl` is, and its variables.
struct Convert {
    program: u32,
    seen: c_int,
    size: c_int,
    colors: c_int,
}

/// The one that `scale.glsl` is.
struct Scale {
    program: u32,
    axis: c_int,
    scale: c_int,
    taps: c_int,
    last: c_int,
}

/// A picture that's scaled in two steps: narrower first, and then lower.
struct Smaller {
    from: (u32, u32),
    to: (u32, u32),
    narrower: Target,
    copy: Target,
}

/// A texture that's drawn to, and read.
struct Target {
    texture: u32,
    target: u32,
}

impl Target {
    fn new(gl: &Current, format: u32, size: (u32, u32)) -> Result<Self> {
        let texture = gl.texture(format, size, gl::NEAREST)?;
        let target = gl.target(texture);
        let target = target.inspect_err(|_| gl.forget(texture))?;
        Ok(Self { texture, target })
    }

    fn forget(&self, gl: &Current) {
        gl.forget_target(self.target);
        gl.forget(self.texture);
    }
}

/// An encoder's image, to draw to: its brightness, and its colors in half the size.
pub struct Output {
    /// They're the GPU's as long as these are.
    _images: [Image; 2],
    planes: [Target; 2],
    size: (u32, u32),
}

impl Converter {
    pub fn new(display: &Arc<Display>) -> Result<Self> {
        let context = Context::new(display, For::Textures)?;
        let gl = context.enter(None)?;
        let program = gl.program(include_str!("convert.glsl"))?;
        let convert = Convert {
            program,
            seen: gl.variable(program, c"seen"),
            size: gl.variable(program, c"size"),
            colors: gl.variable(program, c"colors"),
        };
        let program = gl.program(include_str!("scale.glsl"))?;
        let scale = Scale {
            program,
            axis: gl.variable(program, c"axis"),
            scale: gl.variable(program, c"scale"),
            taps: gl.variable(program, c"taps"),
            last: gl.variable(program, c"last"),
        };
        drop(gl);
        Ok(Self {
            context,
            convert,
            scale,
            inputs: Vec::new(),
            smaller: None,
        })
    }

    /// Makes an encoder's image something to draw to.
    pub fn output(&self, surface: &Surface) -> Result<Output> {
        let shared = surface.share(true)?;
        let display = self.context.display();
        let images = [display.import(&shared[0])?, display.import(&shared[1])?];
        let gl = self.context.enter(None)?;
        let plane = |image| {
            let texture = gl.texture_of(image, gl::NEAREST)?;
            let target = gl.target(texture)?;
            anyhow::Ok(Target { texture, target })
        };
        Ok(Output {
            planes: [plane(&images[0])?, plane(&images[1])?],
            _images: images,
            size: surface.size,
        })
    }

    /// Lets go of what it read.
    pub fn rest(&mut self) -> Result<()> {
        let gl = self.context.enter(None)?;
        for (_, texture) in self.inputs.drain(..) {
            gl.forget(texture);
        }
        if let Some(smaller) = self.smaller.take() {
            smaller.narrower.forget(&gl);
            smaller.copy.forget(&gl);
        }
        Ok(())
    }

    /// Draws a picture to an encoder's image, of which `size` is to be seen. It's all there when
    /// this returns.
    pub fn convert(&mut self, from: &Texture, to: &Output, size: (u32, u32)) -> Result<()> {
        let gl = self.context.enter(None)?;
        let mut picture = match self
            .inputs
            .iter()
            .position(|(it, _)| Arc::ptr_eq(it, &from.image))
        {
            Some(known) => {
                let input = self.inputs.remove(known);
                let texture = input.1;
                self.inputs.push(input);
                texture
            }
            None => {
                if self.inputs.len() == MOST_INPUTS {
                    gl.forget(self.inputs.remove(0).1);
                }
                let texture = gl.texture_of(&from.image, gl::NEAREST)?;
                self.inputs.push((from.image.clone(), texture));
                texture
            }
        };
        let mut seen = from.size;
        if let Some(to) = from.scaled.filter(|to| *to != from.size) {
            if (self.smaller.as_ref()).is_none_or(|it| (it.from, it.to) != (from.size, to)) {
                if let Some(old) = self.smaller.take() {
                    old.narrower.forget(&gl);
                    old.copy.forget(&gl);
                }
                self.smaller = Some(Smaller {
                    from: from.size,
                    to,
                    narrower: Target::new(&gl, gl::RGBA16F, (to.0, from.size.1))?,
                    copy: Target::new(&gl, gl::RGBA8, to)?,
                });
            }
            if let Some(smaller) = &self.smaller {
                self.scale.draw(&gl, picture, smaller);
                picture = smaller.copy.texture;
            }
            seen = to;
        }

        let Convert {
            program,
            seen: at_seen,
            size: at_size,
            colors,
        } = self.convert;
        // (What's encoded has an even number of rows and columns.)
        let seen = (seen.0 & !1, seen.1 & !1);
        unsafe {
            (gl.glUseProgram)(program);
            (gl.glUniform2i)(at_seen, seen.0 as i32, seen.1 as i32);
            (gl.glUniform2i)(at_size, size.0 as i32, size.1 as i32);
        }
        gl.bind(0, picture);
        for (plane, target) in (0..).zip(&to.planes) {
            unsafe { (gl.glUniform1i)(colors, plane) };
            let part = |all: u32| all.div_ceil(1 << plane);
            gl.draw(target.target, (0, 0), (part(to.size.0), part(to.size.1)));
        }
        // The encoder doesn't wait for this by itself with every driver.
        unsafe { (gl.glFinish)() };
        gl.check("drawing for the encoder")
    }
}

impl Scale {
    fn draw(&self, gl: &Current, picture: u32, smaller: &Smaller) {
        let (from, to) = (smaller.from, smaller.to);
        unsafe { (gl.glUseProgram)(self.program) };
        let step = |axis: i32, picture, (length, to): (u32, u32), target: &Target, size| {
            unsafe {
                (gl.glUniform1i)(self.axis, axis);
                (gl.glUniform1f)(self.scale, length as f32 / to as f32);
                (gl.glUniform1i)(self.taps, taps(length, to));
                (gl.glUniform1i)(self.last, length as i32 - 1);
            }
            gl.bind(0, picture);
            gl.draw(target.target, (0, 0), size);
        };
        let narrower = &smaller.narrower;
        step(0, picture, (from.0, to.0), narrower, (to.0, from.1));
        step(1, narrower.texture, (from.1, to.1), &smaller.copy, to);
    }
}

/// How many texels each pixel is made of, for `from` of them along an axis scaled to `to`
/// pixels: the filter reaches two pixels either way. (As in `../scale.rs`.)
pub fn taps(from: u32, to: u32) -> i32 {
    2 * (2 * from).div_ceil(to) as i32
}
