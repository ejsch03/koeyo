use super::*;
use crate::{
    hevc::Color,
    linux::{
        decoder::{Picture, Planes},
        egl::gl,
        gpu::Upload,
    },
};
use std::{os::fd::AsFd, thread, time::Instant};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, delegate_noop,
    globals::{GlobalList, GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer::WlBuffer,
        wl_compositor::WlCompositor,
        wl_registry::{self, WlRegistry},
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
        wl_surface::WlSurface,
    },
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::XdgToplevel,
    xdg_wm_base::{self, XdgWmBase},
};

const fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
    Area {
        x,
        y,
        width,
        height,
    }
}

/// An app's window.
struct App {
    queue: EventQueue<Desktop>,
    globals: GlobalList,
    connection: Connection,
    window: WlSurface,
}

struct Desktop;

impl App {
    /// `None` where there's no Wayland. (It isn't on the screen until it has [something to
    /// show](Self::show).)
    fn new() -> Option<Self> {
        let connection = Connection::connect_to_env().ok()?;
        let (globals, queue) = registry_queue_init::<Desktop>(&connection).unwrap();
        let compositor: WlCompositor = globals.bind(&queue.handle(), 1..=4, ()).unwrap();
        let window = compositor.create_surface(&queue.handle(), ());
        Some(Self {
            queue,
            globals,
            connection,
            window,
        })
    }

    /// Fills it with a color, and has it on the screen.
    fn show(&mut self, (width, height): (i32, i32), color: u32) {
        let handle = self.queue.handle();
        let base: XdgWmBase = self.globals.bind(&handle, 1..=1, ()).unwrap();
        let role = base.get_xdg_surface(&self.window, &handle, ());
        role.get_toplevel(&handle, ());
        self.window.commit();
        self.queue.roundtrip(&mut Desktop).unwrap();
        let path = std::env::temp_dir().join(format!("koeyo-test-{}", std::process::id()));
        std::fs::write(&path, color.to_ne_bytes().repeat((width * height) as usize)).unwrap();
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let shm: WlShm = self.globals.bind(&handle, 1..=1, ()).unwrap();
        let pool = shm.create_pool(file.as_fd(), width * height * 4, &handle, ());
        let format = wl_shm::Format::Xrgb8888;
        let buffer = pool.create_buffer(0, width, height, width * 4, format, &handle, ());
        self.window.attach(Some(&buffer), 0, 0);
        self.window.damage(0, 0, width, height);
        self.window.commit();
        self.queue.roundtrip(&mut Desktop).unwrap();
    }

    fn surface(&self) -> Surface {
        let pointer = |pointer: *mut c_void| NonNull::new(pointer).unwrap();
        let connection = pointer(self.connection.backend().display_ptr().cast());
        let window = pointer(self.window.id().as_ptr().cast());
        // The connection lasts as long as the program.
        std::mem::forget(self.connection.clone());
        // SAFETY: that's what they are.
        unsafe { Surface::new(Parent::Wayland(connection, window)) }.unwrap()
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for Desktop {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgSurface, ()> for Desktop {
    fn event(
        _: &mut Self,
        surface: &XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
        }
    }
}

impl Dispatch<XdgWmBase, ()> for Desktop {
    fn event(
        _: &mut Self,
        base: &XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

delegate_noop!(Desktop: WlCompositor);
delegate_noop!(Desktop: WlShmPool);
delegate_noop!(Desktop: ignore WlShm);
delegate_noop!(Desktop: ignore WlBuffer);
delegate_noop!(Desktop: ignore WlSurface);
delegate_noop!(Desktop: ignore XdgToplevel);

/// A decoded picture, with that luma and chroma, in a texture that's larger, and gray there.
fn planes(
    gpu: &Gpu,
    size: (u32, u32),
    luma: impl Fn(u32, u32) -> u8,
    chroma: impl Fn(u32, u32) -> [u8; 2],
) -> Arc<Planes> {
    let room = (size.0 + 64, size.1 + 32);
    let context = Upload::context(&gpu.display).unwrap();
    let bright = (0..room.0 * room.1).map(|i| match (i % room.0, i / room.0) {
        (x, y) if x >= size.0 || y >= size.1 => 128,
        (x, y) => luma(x, y),
    });
    let half = (room.0 / 2, room.1 / 2);
    let colors = (0..half.0 * half.1).flat_map(|i| match (i % half.0, i / half.0) {
        (x, y) if x >= size.0 / 2 || y >= size.1 / 2 => [128, 128],
        (x, y) => chroma(x, y),
    });
    let plane = |format, size: (u32, u32), pixels: Vec<u8>| {
        let upload = Upload::new(&context, format, size).unwrap();
        let pitch = pixels.len() / size.1 as usize;
        upload.fill(&pixels, pitch).unwrap();
        upload.image().unwrap()
    };
    let bright = plane(gl::RED, room, bright.collect());
    let colors = plane(gl::RG, half, colors.collect());
    Arc::new(Planes {
        images: [bright, colors],
        room,
    })
}

#[test]
fn a_small_picture_tells_what_shows() {
    let Some(app) = App::new() else { return };
    let surface = app.surface();
    let canvas = surface.canvas();
    let gpu = canvas.gpus().unwrap().find_map(Result::ok).unwrap();
    let mut painter = Painter::new(&gpu, &canvas).unwrap();
    assert_eq!(painter.look().unwrap(), None);
    // White on the left and black on the right.
    let size = (960, 540);
    let white = |x, _| if x < size.0 / 2 { 235 } else { 16 };
    let planes = planes(&gpu, size, white, |_, _| [128, 128]);
    let color = Color {
        full_range: false,
        bt709: true,
    };
    painter
        .paint(&Picture {
            texture: &planes,
            size,
            color,
        })
        .unwrap();
    let look = painter.look().unwrap().unwrap();
    assert_eq!(look.size, (480, 270));
    for (i, pixel) in look.pixels.as_chunks::<4>().0.iter().enumerate() {
        let x = i % 480;
        if !(236..244).contains(&x) {
            let expected = [if x < 240 { 255 } else { 0 }; 3];
            let off = expected.iter().zip(pixel).any(|(a, b)| b.abs_diff(*a) > 2);
            assert!(!off, "{x}, {}: {pixel:?}", i / 480);
        }
    }
    // Painting goes on, and then someone else does it.
    assert!(surface.place(area(5, 5, 300, 200), area(5, 5, 300, 200), 1.5));
    assert!(!surface.place(area(5, 5, 300, 200), area(5, 5, 300, 200), 1.5));
    painter.repaint().unwrap();
    assert!(surface.cut_out(area(5, 5, 300, 200), Some(area(9, 9, 50, 50)), 8));
    painter.repaint().unwrap();
    let began = Instant::now();
    let next = thread::spawn(move || Painter::new(&gpu, &canvas).map(drop));
    thread::sleep(Duration::from_millis(50));
    drop(painter);
    next.join().unwrap().unwrap();
    assert!(began.elapsed() < Duration::from_millis(450), "it was told");
    surface.hide();
    assert!(!surface.is_seen());
}

/// To be looked at: a blue window with a picture in it, for some seconds.
#[test]
#[ignore = "it opens a window"]
fn a_picture_shows_in_a_window() {
    let mut app = App::new().unwrap();
    app.show((900, 600), 0x0030_50a0);
    let surface = app.surface();
    let canvas = surface.canvas();
    let gpu = canvas.gpus().unwrap().find_map(Result::ok).unwrap();
    let mut painter = Painter::new(&gpu, &canvas).unwrap();
    // Red on the left and green on the right, with white lines, and a white upper left corner.
    let size = (1280, 720);
    let luma = |x, y| match (x, y) {
        (..100, ..60) => 235,
        _ if x % 80 == 0 || y % 80 == 0 => 235,
        _ => 100,
    };
    let chroma = |x, _| {
        if x < size.0 / 4 {
            [100, 212]
        } else {
            [100, 60]
        }
    };
    let planes = planes(&gpu, size, luma, chroma);
    let color = Color {
        full_range: false,
        bt709: true,
    };
    let seen = area(50, 50, 800, 500);
    surface.place(seen, seen.fit(size), 1.0);
    surface.cut_out(seen, Some(area(600, 300, 200, 150)), 24);
    let began = Instant::now();
    while began.elapsed() < Duration::from_secs(12) {
        let picture = Picture {
            texture: &planes,
            size,
            color,
        };
        painter.paint(&picture).unwrap();
        app.queue.roundtrip(&mut Desktop).unwrap();
        thread::sleep(Duration::from_millis(16));
    }
    assert!(surface.is_seen());
}
