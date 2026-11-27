//! Wayland protocol handlers and output enumeration.

use smithay_client_toolkit::compositor::CompositorHandler;
use smithay_client_toolkit::delegate_registry;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::client::protocol::{wl_output, wl_surface};
use smithay_client_toolkit::reexports::client::{Connection, Proxy, QueueHandle};
use smithay_client_toolkit::reexports::protocols::ext::background_effect::v1::client::{
    ext_background_effect_manager_v1::{self, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
};
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{
    LayerShellHandler, LayerSurface, LayerSurfaceConfigure,
};
use smithay_client_toolkit::shm::{Shm, ShmHandler};

use crate::overlay::Overlay;

impl CompositorHandler for Overlay {
    fn scale_factor_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        new_factor: i32,
    ) {
        if new_factor > 0 && new_factor != self.scale && surface == self.layer.wl_surface() {
            self.scale = new_factor;
            self.shaped.dirty = true;
            if self.configured {
                if self.layer.wl_surface().version() >= 3 {
                    self.layer.wl_surface().set_buffer_scale(self.scale);
                }
                self.dirty = true;
            }
        }
    }

    fn transform_changed(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _new_transform: wl_output::Transform,
    ) {
    }

    fn frame(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _surface: &wl_surface::WlSurface,
        _time: u32,
    ) {
    }

    fn surface_enter(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if surface == self.layer.wl_surface() {
            self.surface_output = Some(output.clone());
            self.refresh_screen();
            self.reflow();
        }
    }

    fn surface_leave(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        output: &wl_output::WlOutput,
    ) {
        if surface == self.layer.wl_surface() && self.surface_output.as_ref() == Some(output) {
            self.surface_output = None;
        }
    }
}

impl LayerShellHandler for Overlay {
    fn closed(&mut self, _conn: &Connection, _qh: &QueueHandle<Self>, _layer: &LayerSurface) {
        self.stopped = true;
    }

    fn configure(
        &mut self,
        _conn: &Connection,
        _qh: &QueueHandle<Self>,
        _layer: &LayerSurface,
        configure: LayerSurfaceConfigure,
        _serial: u32,
    ) {
        // Width/height 0 means the compositor lets us choose; use the current text layout
        let (want_w, want_h) = if self.text.is_empty() {
            (self.init_w(), self.init_h())
        } else {
            self.layout()
        };
        self.width = if configure.new_size.0 != 0 {
            configure.new_size.0
        } else {
            want_w
        };
        self.height = if configure.new_size.1 != 0 {
            configure.new_size.1
        } else {
            want_h
        };
        self.configured = true;
        if self.layer.wl_surface().version() >= 3 {
            self.layer.wl_surface().set_buffer_scale(self.scale);
        }

        // Draw nothing before a subtitle arrives; while shown, re-layout (width/scale changes may change line count)
        if self.text.is_empty() && !self.shown {
            return;
        }
        self.dirty = true;
    }
}

impl OutputHandler for Overlay {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn update_output(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if self.surface_output.as_ref() == Some(&output) {
            self.refresh_screen();
            self.reflow();
        }
    }

    fn output_destroyed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        output: wl_output::WlOutput,
    ) {
        if self.surface_output.as_ref() == Some(&output) {
            self.surface_output = None;
        }
    }
}

/// User data for the background-effect proxies. We don't need any of their events.
#[derive(Debug)]
pub struct EffectData;

impl smithay_client_toolkit::dispatch2::Dispatch2<ExtBackgroundEffectManagerV1, Overlay>
    for EffectData
{
    fn event(
        &self,
        _: &mut Overlay,
        _: &ExtBackgroundEffectManagerV1,
        _: ext_background_effect_manager_v1::Event,
        _: &Connection,
        _: &QueueHandle<Overlay>,
    ) {
    }
}

impl smithay_client_toolkit::dispatch2::Dispatch2<ExtBackgroundEffectSurfaceV1, Overlay>
    for EffectData
{
    fn event(
        &self,
        _: &mut Overlay,
        _: &ExtBackgroundEffectSurfaceV1,
        _: ext_background_effect_surface_v1::Event,
        _: &Connection,
        _: &QueueHandle<Overlay>,
    ) {
    }
}

impl ShmHandler for Overlay {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Overlay {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    smithay_client_toolkit::registry_handlers![OutputState];
}

delegate_registry!(Overlay);
smithay_client_toolkit::delegate_dispatch2!(Overlay);

/// Output enumerated at startup.
pub struct OutputEntry {
    pub name: String,
    pub size: Option<(u32, u32)>,
    pub output: wl_output::WlOutput,
}

/// Used to enumerate outputs at startup (names and logical sizes).
pub struct OutputProbe {
    registry_state: RegistryState,
    output_state: OutputState,
}

impl OutputProbe {
    pub fn new(
        globals: &smithay_client_toolkit::reexports::client::globals::GlobalList,
        qh: &QueueHandle<Self>,
    ) -> Self {
        Self {
            registry_state: RegistryState::new(globals),
            output_state: OutputState::new(globals, qh),
        }
    }

    pub fn state(&self) -> &OutputState {
        &self.output_state
    }
}

impl ProvidesRegistryState for OutputProbe {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    smithay_client_toolkit::registry_handlers![OutputState];
}

impl OutputHandler for OutputProbe {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }

    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}

    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

delegate_registry!(OutputProbe);
smithay_client_toolkit::delegate_dispatch2!(OutputProbe);

/// List output names (for --output all).
pub fn output_names(conn: &Connection) -> anyhow::Result<Vec<String>> {
    let (globals, mut queue) = registry_queue_init::<OutputProbe>(conn)?;
    let qh = queue.handle();
    let mut probe = OutputProbe::new(&globals, &qh);
    queue.roundtrip(&mut probe)?;
    Ok(probe
        .state()
        .outputs()
        .filter_map(|o| probe.state().info(&o))
        .map(|info| info.name.unwrap_or(info.model))
        .collect())
}
