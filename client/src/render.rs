/// Current state of the rendering thread.
#[atomic_enum::atomic_enum]
#[derive(Default)]
pub enum RenderStateKind {
    #[default]
    Pass,
    Reload,
    Quit,
}
