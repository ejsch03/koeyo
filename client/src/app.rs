use crate::prelude::*;

use egui_wgpu::{RendererOptions, ScreenDescriptor};
use potaru::{Frame, State as PotaruState};
use wgpu::CurrentSurfaceTexture;
use winit::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, EventLoop},
    window::{Window, WindowId},
};

pub fn run() {
    tracing_subscriber::fmt::init();

    let rt = tokio::runtime::Runtime::new().unwrap();

    let event_loop = EventLoop::<Frame>::with_user_event().build().unwrap();
    let proxy = event_loop.create_proxy();

    // potaru::start() calls tokio::spawn internally, so enter the runtime.
    let _guard = rt.enter();
    let (running, mut rx) = potaru::start(2).expect("failed to start capture");
    tokio::spawn(async move {
        while let Some(frame) = rx.recv().await {
            if proxy.send_event(frame).is_err() {
                break; // event loop closed
            }
        }
    });

    let mut app = App {
        state: None,
        running,
        _rt: rt,
    };

    event_loop.run_app(&mut app).unwrap();
}

// ── App shell ────────────────────────────────────────────────────────────────

struct App {
    state: Option<State>,
    // rx: Receiver<Frame>,
    running: PotaruState,
    _rt: tokio::runtime::Runtime,
}

impl ApplicationHandler<Frame> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let window = Arc::new(
            event_loop
                .create_window(
                    winit::window::WindowAttributes::default()
                        .with_title("potaru preview")
                        .with_inner_size(winit::dpi::LogicalSize::new(1280u32, 720u32)),
                )
                .unwrap(),
        );

        self.state = Some(pollster::block_on(State::new(Arc::clone(&window))));
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, frame: Frame) {
        let Some(state) = &mut self.state else { return };
        state.update_texture(&frame);
        state.window.request_redraw();
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let Some(state) = &mut self.state else { return };

        // Feed input to egui first.
        let response = state.egui_state.on_window_event(&state.window, &event);
        if response.consumed {
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                self.running.stop();
                event_loop.exit();
            }
            WindowEvent::Resized(size) => {
                state.resize(size.width.max(1), size.height.max(1));
            }
            WindowEvent::RedrawRequested => {
                state.render();
            }
            _ => {}
        }
    }
}

// ── Render state ─────────────────────────────────────────────────────────────

struct State {
    window: Arc<Window>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    surface_config: wgpu::SurfaceConfiguration,

    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,

    /// Current frame texture. Recreated if dimensions change.
    capture_texture: Option<CaptureTexture>,

    fps: FpsHandles,
}

struct CaptureTexture {
    texture: wgpu::Texture,
    id: egui::TextureId,
    width: u32,
    height: u32,
}

impl State {
    async fn new(window: Arc<Window>) -> Self {
        let size = window.inner_size();

        let instance = wgpu::Instance::default();

        let surface = instance.create_surface(Arc::clone(&window)).unwrap();

        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
            })
            .await
            .expect("no suitable GPU adapter");

        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .expect("failed to create device");

        let surface_caps = surface.get_capabilities(&adapter);
        let surface_format = surface_caps
            .formats
            .iter()
            .find(|&&f| {
                f == wgpu::TextureFormat::Bgra8Unorm || f == wgpu::TextureFormat::Rgba8Unorm
            })
            .copied()
            .unwrap_or(surface_caps.formats[0]);

        let surface_config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: surface_format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            alpha_mode: surface_caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &surface_config);

        let egui_ctx = egui::Context::default();
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui::ViewportId::ROOT,
            &window,
            None,
            None,
            None,
        );
        // TODO - configure renderer options
        let egui_renderer =
            egui_wgpu::Renderer::new(&device, surface_format, RendererOptions::default());

        let fps = FpsHandles::init();

        Self {
            window,
            device,
            queue,
            surface,
            surface_config,
            egui_ctx,
            egui_state,
            egui_renderer,
            capture_texture: None,
            fps,
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        self.surface_config.width = width;
        self.surface_config.height = height;
        self.surface.configure(&self.device, &self.surface_config);
    }

    /// Upload a new frame to the GPU texture, recreating it if dimensions changed.
    fn update_texture(&mut self, frame: &Frame) {
        let needs_recreate = self
            .capture_texture
            .as_ref()
            .map(|t| t.width != frame.width || t.height != frame.height)
            .unwrap_or(true);

        if needs_recreate {
            // Unregister old texture from egui.
            if let Some(old) = self.capture_texture.take() {
                self.egui_renderer.free_texture(&old.id);
            }

            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("capture"),
                size: wgpu::Extent3d {
                    width: frame.width,
                    height: frame.height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                // Most compositors send BGRA; normalise to Rgba8 on upload.
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });

            let view = texture.create_view(&Default::default());
            let id = self.egui_renderer.register_native_texture(
                &self.device,
                &view,
                wgpu::FilterMode::Linear,
            );

            self.capture_texture = Some(CaptureTexture {
                texture,
                id,
                width: frame.width,
                height: frame.height,
            });
        }

        let ct = self.capture_texture.as_ref().unwrap();

        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &ct.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &frame.data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(frame.stride),
                rows_per_image: Some(frame.height),
            },
            wgpu::Extent3d {
                width: frame.width,
                height: frame.height,
                depth_or_array_layers: 1,
            },
        );

        self.fps.updater.incr();
    }

    fn render(&mut self) {
        let surface_texture = match self.surface.get_current_texture() {
            CurrentSurfaceTexture::Success(t) | CurrentSurfaceTexture::Suboptimal(t) => t,
            CurrentSurfaceTexture::Timeout | CurrentSurfaceTexture::Occluded => return,
            CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Lost => {
                let (w, h) = (self.surface_config.width, self.surface_config.height);
                self.resize(w, h);
                return;
            }
            CurrentSurfaceTexture::Validation => {
                tracing::error!("wgpu validation error on get_current_texture");
                return;
            }
        };

        let view = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        // ── egui UI ──────────────────────────────────────────────────────────

        let raw_input = self.egui_state.take_egui_input(&self.window);
        let full_output = self.egui_ctx.run_ui(raw_input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show_inside(ctx, |ui| {
                    if let Some(ct) = &self.capture_texture {
                        let available = ui.available_size();
                        // Letterbox — preserve aspect ratio.
                        let aspect = ct.width as f32 / ct.height as f32;
                        let (w, h) = if available.x / available.y > aspect {
                            (available.y * aspect, available.y)
                        } else {
                            (available.x, available.x / aspect)
                        };
                        ui.centered_and_justified(|ui| {
                            ui.image(egui::load::SizedTexture::new(ct.id, egui::vec2(w, h)));
                        });
                    } else {
                        ui.centered_and_justified(|ui| {
                            ui.label("waiting for first frame…");
                        });
                    }
                });

            // Overlay: fps + dimensions
            egui::Window::new("info")
                .title_bar(false)
                .resizable(false)
                .anchor(egui::Align2::LEFT_TOP, egui::vec2(8.0, 8.0))
                .show(ctx, |ui| {
                    ui.label(format!("fps: {:.1}", self.fps.current.get()));
                    if let Some(ct) = &self.capture_texture {
                        ui.label(format!("{}x{}", ct.width, ct.height));
                    }
                });
        });

        self.egui_state
            .handle_platform_output(&self.window, full_output.platform_output);

        let tris = self
            .egui_ctx
            .tessellate(full_output.shapes, full_output.pixels_per_point);

        let screen = ScreenDescriptor {
            size_in_pixels: [self.surface_config.width, self.surface_config.height],
            pixels_per_point: full_output.pixels_per_point,
        };

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());

        for (id, delta) in &full_output.textures_delta.set {
            self.egui_renderer
                .update_texture(&self.device, &self.queue, *id, delta);
        }
        self.egui_renderer
            .update_buffers(&self.device, &self.queue, &mut encoder, &tris, &screen);

        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("egui"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    ..Default::default()
                })
                .forget_lifetime();

            self.egui_renderer.render(&mut pass, &tris, &screen);
        }

        for id in &full_output.textures_delta.free {
            self.egui_renderer.free_texture(id);
        }
        self.queue.submit(std::iter::once(encoder.finish()));
        surface_texture.present();
    }
}
