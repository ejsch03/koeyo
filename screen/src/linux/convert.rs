//! Makes of captured pictures what encoders take, and smaller ones of large ones on the way.

use super::{
    egl::{Context, Current, Display, For, Image, gl},
    gpu::Texture,
    pipewire::{Drawing, Pointer},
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
    /// How the pointer looks, as a texture.
    pointer: Option<(Arc<Drawing>, u32)>,
}

/// The program that `convert.glsl` is, and its variables.
struct Convert {
    program: u32,
    seen: c_int,
    size: c_int,
    colors: c_int,
    pointer: Over,
}

/// The one that `scale.glsl` is.
struct Scale {
    program: u32,
    axis: c_int,
    scale: c_int,
    taps: c_int,
    last: c_int,
    pointer: Over,
}

/// Where a program is told that the pointer is.
struct Over(c_int);

impl Over {
    /// (Its looks are the second texture.)
    fn new(gl: &Current, program: u32) -> Self {
        let looks = gl.variable(program, c"pointer");
        unsafe {
            (gl.glUseProgram)(program);
            (gl.glUniform1i)(looks, 1);
        }
        Self(gl.variable(program, c"pointer_at"))
    }

    /// For the program that's used now.
    fn set(&self, gl: &Current, [x, y, width, height]: [i32; 4]) {
        unsafe { (gl.glUniform4i)(self.0, x, y, width, height) };
    }
}

/// Where there's no pointer.
const NOWHERE: [i32; 4] = [0; 4];

/// Has the pointer's looks ready as the second texture, and returns where it is: its place, and
/// its size.
fn ready(
    gl: &Current,
    known: &mut Option<(Arc<Drawing>, u32)>,
    pointer: &Pointer,
) -> Result<[i32; 4]> {
    let Some(looks) = pointer.drawing.as_ref().filter(|_| pointer.shows) else {
        return Ok(NOWHERE);
    };
    let texture = match known {
        Some((it, texture)) if Arc::ptr_eq(it, looks) => *texture,
        _ => {
            let texture = gl.texture(gl::RGBA8, looks.size, gl::NEAREST)?;
            if let Some((_, old)) = known.replace((looks.clone(), texture)) {
                gl.forget(old);
            }
            let (width, height) = (looks.size.0 as i32, looks.size.1 as i32);
            let (format, bits) = (gl::RGBA, gl::UNSIGNED_BYTE);
            let from = looks.pixels.as_ptr().cast();
            unsafe {
                let to = gl::TEXTURE_2D;
                (gl.glBindTexture)(to, texture);
                (gl.glPixelStorei)(gl::UNPACK_ALIGNMENT, 1);
                (gl.glPixelStorei)(gl::UNPACK_ROW_LENGTH, 0);
                (gl.glTexSubImage2D)(to, 0, 0, 0, width, height, format, bits, from);
            }
            texture
        }
    };
    gl.bind(1, texture);
    // (Textures that are made from here on aren't to take its place.)
    unsafe { (gl.glActiveTexture)(gl::TEXTURE0) };
    let ((x, y), (right, down)) = (pointer.at, pointer.inside);
    let (width, height) = looks.size;
    Ok([x - right, y - down, width as i32, height as i32])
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
            pointer: Over::new(&gl, program),
        };
        let program = gl.program(include_str!("scale.glsl"))?;
        let scale = Scale {
            program,
            axis: gl.variable(program, c"axis"),
            scale: gl.variable(program, c"scale"),
            taps: gl.variable(program, c"taps"),
            last: gl.variable(program, c"last"),
            pointer: Over::new(&gl, program),
        };
        drop(gl);
        Ok(Self {
            context,
            convert,
            scale,
            inputs: Vec::new(),
            smaller: None,
            pointer: None,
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
        if let Some((_, texture)) = self.pointer.take() {
            gl.forget(texture);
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
        let mut pointer = match &from.pointer {
            Some(pointer) => ready(&gl, &mut self.pointer, pointer)?,
            None => NOWHERE,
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
                self.scale.draw(&gl, picture, pointer, smaller);
                picture = smaller.copy.texture;
                // (It's in there now.)
                pointer = NOWHERE;
            }
            seen = to;
        }

        let Convert {
            program,
            seen: at_seen,
            size: at_size,
            colors,
            pointer: over,
        } = &self.convert;
        // (What's encoded has an even number of rows and columns.)
        let seen = (seen.0 & !1, seen.1 & !1);
        unsafe {
            (gl.glUseProgram)(*program);
            (gl.glUniform2i)(*at_seen, seen.0 as i32, seen.1 as i32);
            (gl.glUniform2i)(*at_size, size.0 as i32, size.1 as i32);
        }
        over.set(&gl, pointer);
        gl.bind(0, picture);
        for (plane, target) in (0..).zip(&to.planes) {
            unsafe { (gl.glUniform1i)(*colors, plane) };
            let part = |all: u32| all.div_ceil(1 << plane);
            gl.draw(target.target, (0, 0), (part(to.size.0), part(to.size.1)));
        }
        // The encoder doesn't wait for this by itself with every driver.
        unsafe { (gl.glFinish)() };
        gl.check("drawing for the encoder")
    }
}

impl Scale {
    fn draw(&self, gl: &Current, picture: u32, pointer: [i32; 4], smaller: &Smaller) {
        let (from, to) = (smaller.from, smaller.to);
        unsafe { (gl.glUseProgram)(self.program) };
        let step = |axis: i32, picture, (length, to): (u32, u32), target: &Target, size| {
            // (From the first step on, it's in the picture.)
            self.pointer
                .set(gl, if axis == 0 { pointer } else { NOWHERE });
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        linux::{testing, va::VA_SURFACE_ATTRIB_USAGE_HINT_ENCODER},
        testing::gpus,
    };

    /// How bright a picture of one gray is with a pointer over it, half of which covers what's
    /// below, and half of which lets half of it through.
    #[test]
    fn the_pointer_is_drawn_over_the_picture() {
        const SIZE: (u32, u32) = (256, 128);
        const GRAY: u8 = 100;
        let looks = Drawing {
            size: (32, 16),
            pixels: (0..16 * 32)
                .flat_map(|i| match i % 32 < 16 {
                    true => [255; 4],
                    false => [0, 0, 0, 128],
                })
                .collect(),
        };
        let mut pointer = Pointer {
            shows: true,
            at: (64, 32),
            inside: (4, 2),
            drawing: Some(Arc::new(looks)),
        };
        let luma = |gray: f32| 16.0 + gray * 219.0 / 255.0;
        for gpu in gpus() {
            let upload = testing::upload(&gpu, SIZE);
            let pixels = vec![GRAY; (SIZE.0 * SIZE.1 * 4) as usize];
            upload.fill(&pixels, SIZE.0 as usize * 4).unwrap();
            let mut picture = Texture::new(upload.image().unwrap(), SIZE);
            let hint = VA_SURFACE_ATTRIB_USAGE_HINT_ENCODER;
            let surfaces = gpu.video.surfaces(SIZE, 1, hint).unwrap();
            let mut converter = Converter::new(&gpu.display).unwrap();
            let output = converter.output(&surfaces[0]).unwrap();
            let mut drawn = |pointer: &Pointer, to: (u32, u32)| {
                picture.pointer = Some(Arc::new(pointer.clone()));
                picture.scaled = (to != SIZE).then_some(to);
                converter.convert(&picture, &output, SIZE).unwrap();
                let gl = converter.context.enter(None).unwrap();
                let read = gl.read(output.planes[0].target, SIZE, gl::RED).unwrap();
                move |x: u32, y: u32| f32::from(read[(y * SIZE.0 + x) as usize])
            };
            let near = |is: f32, gray: f32| {
                assert!((is - luma(gray)).abs() <= 2.0, "{is} for {gray}");
            };
            let (gray, half) = (f32::from(GRAY), f32::from(GRAY) * 127.0 / 255.0);
            // It's where it says, less what's left of and above the spot it points with.
            let at = drawn(&pointer, SIZE);
            for (x, y, wanted) in [
                (59, 30, gray),
                (60, 29, gray),
                (60, 30, 255.0),
                (75, 45, 255.0),
                (76, 45, half),
                (91, 45, half),
                (92, 45, gray),
                (75, 46, gray),
            ] {
                near(at(x, y), wanted);
            }
            // In a smaller picture, it's smaller too. (Not right at its edges, which blend.)
            let at = drawn(&pointer, (SIZE.0 / 2, SIZE.1 / 2));
            for (x, y, wanted) in [
                (26, 18, gray),
                (33, 18, 255.0),
                (42, 18, half),
                (50, 18, gray),
            ] {
                near(at(x, y), wanted);
            }
            // It may reach over the edge, and it may not show.
            pointer.at = (0, 0);
            let at = drawn(&pointer, SIZE);
            near(at(0, 0), 255.0);
            near(at(12, 13), half);
            pointer.shows = false;
            near(drawn(&pointer, SIZE)(0, 0), gray);
            (pointer.shows, pointer.at) = (true, (64, 32));
        }
    }
}
