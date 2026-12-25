use super::*;

const fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
    Area {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn pictures_fit_in() {
    let room = area(10, 20, 1600, 1000);
    assert_eq!(room.fit((1920, 1080)), area(10, 70, 1600, 900));
    assert_eq!(room.fit((500, 1000)), area(560, 20, 500, 1000));
    assert_eq!(room.fit((50, 100)), area(560, 20, 500, 1000));
    // Nearly its own size is its own size.
    assert_eq!(room.fit((1602, 1001)), area(9, 20, 1602, 1001));
    assert_eq!(room.fit((0, 0)), room);
    assert_eq!(area(0, 0, 0, 0).fit((1920, 1080)), area(0, 0, 0, 0));
}

#[test]
fn what_is_behind_another_window_is_not_seen() {
    // (Beyond all screens, and without a button in the taskbar.)
    let window = |x, y, width, height| unsafe {
        let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let (class, x, y) = (w!("STATIC"), x - 20_000, y - 20_000);
        CreateWindowExW(
            style, class, None, WS_POPUP, x, y, width, height, None, None, None, None,
        )
        .unwrap()
    };
    let show = |window, how| unsafe {
        let _ = ShowWindow(window, how);
    };
    let app = window(0, 0, 400, 300);
    let surface = Surface::new(app).unwrap();
    surface.place(area(50, 50, 200, 100), area(50, 50, 200, 100), 1.0);
    assert!(!surface.is_seen(), "the app's window is hidden");
    show(app, SW_SHOWNOACTIVATE);
    assert!(surface.is_seen());
    surface.hide();
    assert!(!surface.is_seen());
    surface.place(area(50, 50, 200, 100), area(50, 50, 200, 100), 1.0);
    assert!(surface.is_seen());

    // It's behind another that's just as large.
    let other = window(50, 50, 200, 100);
    assert!(!seen::is_behind(surface.window, other), "that's hidden");
    show(other, SW_SHOWNOACTIVATE);
    assert!(seen::is_behind(surface.window, other));
    // Not all of it is.
    surface.place(area(49, 50, 200, 100), area(49, 50, 200, 100), 1.0);
    assert!(!seen::is_behind(surface.window, other));
    surface.place(area(60, 60, 100, 50), area(60, 60, 100, 50), 1.0);
    assert!(seen::is_behind(surface.window, other));
    // The other one may be see-through, or below.
    let style = |style: WINDOW_EX_STYLE| unsafe {
        SetWindowLongPtrW(other, GWL_EXSTYLE, style.0 as isize);
    };
    style(WS_EX_TOOLWINDOW | WS_EX_LAYERED);
    assert!(!seen::is_behind(surface.window, other));
    style(WS_EX_TOOLWINDOW);
    assert!(seen::is_behind(surface.window, other));
    let only_order = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
    unsafe { SetWindowPos(other, Some(app), 0, 0, 0, 0, only_order) }.unwrap();
    assert!(!seen::is_behind(surface.window, other));
    assert!(!seen::is_behind(surface.window, app), "it's in that one");

    show(app, SW_SHOWMINNOACTIVE);
    assert!(!surface.is_seen(), "it's minimized");
    show(app, SW_SHOWNOACTIVATE);
    assert!(surface.is_seen());
    drop(surface);
    for window in [app, other] {
        unsafe { DestroyWindow(window) }.unwrap();
    }
}

#[test]
fn a_small_picture_tells_what_shows() {
    for gpu in crate::testing::gpus() {
        // Never shown.
        let parent = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                64,
                64,
                None,
                None,
                None,
                None,
            )
        }
        .unwrap();
        let surface = Surface::new(parent).unwrap();
        let mut painter = Painter::new(&gpu, &surface.canvas()).unwrap();
        assert_eq!(painter.look().unwrap(), None);
        // White on the left and black on the right, in a texture that's larger, and gray there.
        let (size, room) = ((960, 540), (1024, 576));
        let luma = (0..room.0 * room.1).map(|i| match (i % room.0, i / room.0) {
            (x, y) if x >= size.0 || y >= size.1 => 128,
            (x, _) if x < size.0 / 2 => 235,
            _ => 16,
        });
        let nv12: Vec<u8> = luma.chain((0..room.0 * room.1 / 2).map(|_| 128)).collect();
        let content = D3D11_SUBRESOURCE_DATA {
            pSysMem: nv12.as_ptr().cast(),
            SysMemPitch: room.0,
            SysMemSlicePitch: 0,
        };
        let bind = D3D11_BIND_SHADER_RESOURCE.0 as u32;
        let desc = crate::gpu::texture_desc(DXGI_FORMAT_NV12, room, bind);
        let texture = gpu.texture_for(&desc, Some(&content)).unwrap();
        let color = Color {
            full_range: false,
            bt709: true,
        };
        painter
            .paint(&Picture {
                texture: &texture,
                size,
                color,
            })
            .unwrap();
        let look = painter.look().unwrap().unwrap();
        assert_eq!(look.size, (480, 270), "{}", gpu.name);
        for (i, pixel) in look.pixels.as_chunks::<4>().0.iter().enumerate() {
            let x = i % 480;
            if !(236..244).contains(&x) {
                let [r, g, b] = [if x < 240 { 255 } else { 0 }; 3];
                let off = [r, g, b].iter().zip(pixel).any(|(a, b)| b.abs_diff(*a) > 2);
                assert!(!off, "{}, {x}, {}: {pixel:?}", gpu.name, i / 480);
            }
        }
        // Painting goes on.
        painter.repaint().unwrap();
        drop((painter, surface));
        unsafe { DestroyWindow(parent) }.unwrap();
    }
}
