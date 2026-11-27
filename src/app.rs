//! wlayer entry point: argument dispatch and daemon startup.

use std::io::BufRead;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use cosmic_text::{Buffer, FontSystem, Metrics, SwashCache};
use smithay_client_toolkit::compositor::{CompositorState, Region};
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::reexports::client::Connection;
use smithay_client_toolkit::reexports::client::globals::registry_queue_init;
use smithay_client_toolkit::reexports::protocols::ext::background_effect::v1::client::ext_background_effect_manager_v1::ExtBackgroundEffectManagerV1;
use smithay_client_toolkit::registry::RegistryState;
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell};
use smithay_client_toolkit::shm::Shm;

use crate::cli::parse_args;
use crate::config::{Config, Dim, Effect, LINE_RATIO, PAD_Y_RATIO, Position, hex_rgb};
use crate::ipc::{client_line, client_send, client_status, run_broadcast, spawn_socket};
use crate::overlay::{FRAME_INTERVAL, Overlay, Shaped, TYPE_MIN_TICK, Typing};
use crate::render::{paper_texture, premul_argb};
use crate::wayland::{OutputEntry, OutputProbe};

pub fn run() -> anyhow::Result<()> {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(cmd) = argv.first().map(String::as_str) {
        match cmd {
            "send" => return client_send(&argv[1..]),
            "hide" | "clear" => return client_line(&argv[1..], ":clear"),
            "pause" => return client_line(&argv[1..], ":pause"),
            "resume" => return client_line(&argv[1..], ":resume"),
            "flush" => return client_line(&argv[1..], ":flush"),
            "status" => return client_status(&argv[1..]),
            _ => {}
        }
    }

    let Some(args) = parse_args(argv.into_iter())? else {
        return Ok(());
    };

    if args.output.as_deref() == Some("all") {
        return run_broadcast(&args);
    }

    let mut cfg = Config::load()?;
    // --hold only forces always-visible; otherwise use the config value
    cfg.hold = args.hold || cfg.hold;

    let mut font_system = FontSystem::new();
    let font_family = if cfg.font_family.is_empty() {
        None
    } else {
        let name = cfg.font_family.clone();
        let found = font_system.db_mut().faces().any(|f| {
            f.families
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&name))
        });
        if found {
            Some(name)
        } else {
            eprintln!("[overlay] 找不到字体 {name:?}，改用默认 sans-serif");
            None
        }
    };

    let bar_rgb = hex_rgb(&cfg.bar_color).unwrap_or_else(|| {
        eprintln!("[overlay] bar_color {:?} 无效，使用黑色", cfg.bar_color);
        (0, 0, 0)
    });
    let font_rgb = hex_rgb(&cfg.font_color).unwrap_or_else(|| {
        eprintln!("[overlay] font_color {:?} 无效，使用白色", cfg.font_color);
        (255, 255, 255)
    });
    let alpha = (cfg.opacity.clamp(0.0, 1.0) * 255.0).round() as u8;

    let conn = Connection::connect_to_env()?;
    let (globals, event_queue) = registry_queue_init(&conn)?;
    let qh = event_queue.handle();

    // Enumerate outputs (names + logical sizes) for --output and percentage sizing
    let mut probe_queue = conn.new_event_queue::<OutputProbe>();
    let probe_qh = probe_queue.handle();
    let mut probe = OutputProbe::new(&globals, &probe_qh);
    probe_queue.roundtrip(&mut probe)?;

    let mut outputs: Vec<OutputEntry> = Vec::new();
    for output in probe.state().outputs() {
        let Some(info) = probe.state().info(&output) else {
            continue;
        };
        let name = info.name.clone().unwrap_or_else(|| info.model.clone());
        let size = info
            .logical_size
            .map(|(w, h)| (w.max(1) as u32, h.max(1) as u32));
        outputs.push(OutputEntry { name, size, output });
    }

    let chosen_output = match &args.output {
        Some(name) => match outputs.iter().find(|o| &o.name == name) {
            Some(entry) => Some(entry.output.clone()),
            None => {
                let names: Vec<&str> = outputs.iter().map(|o| o.name.as_str()).collect();
                let available = if names.is_empty() {
                    "(无)".to_string()
                } else {
                    names.join(", ")
                };
                anyhow::bail!("找不到输出 {name:?}；可用: {available}");
            }
        },
        None => None,
    };
    // Screen logical size: use the --output one, or the only output if there is just one
    let screen = match &chosen_output {
        Some(output) => outputs
            .iter()
            .find(|o| &o.output == output)
            .and_then(|o| o.size),
        None if outputs.len() == 1 => outputs[0].size,
        None => None,
    };

    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell =
        LayerShell::bind(&globals, &qh).context("当前合成器不支持 wlr-layer-shell")?;
    let shm = Shm::bind(&globals, &qh)?;

    let layer = layer_shell.create_layer_surface(
        &qh,
        compositor.create_surface(&qh),
        Layer::Overlay,
        Some("wlayer"),
        chosen_output.as_ref(),
    );
    let top = cfg.position == Position::Top;
    // Note: the compositor does not re-configure after hide/show, so anchors/position must not change at runtime
    layer.set_anchor(if top {
        Anchor::TOP | Anchor::LEFT | Anchor::RIGHT
    } else {
        Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT
    });
    let (init_w, init_h) = initial_size(&cfg, screen);
    layer.set_size(init_w, init_h);
    layer.set_exclusive_zone(0); // No exclusive zone; don't push other windows
    layer.set_margin(
        if top { cfg.margin } else { 0 },
        cfg.margin_x,
        if top { 0 } else { cfg.margin },
        cfg.margin_x,
    );
    layer.set_keyboard_interactivity(KeyboardInteractivity::None);

    // Empty input region => pointer events pass through
    let region = Region::new(&compositor)?;
    layer
        .wl_surface()
        .set_input_region(Some(region.wl_region()));

    // Background blur (optional protocol): skip if disabled or unavailable.
    // The effect proxies use `EffectData` as user data; all events are ignored.
    let effect = if cfg.blur {
        match globals.bind::<ExtBackgroundEffectManagerV1, Overlay, crate::wayland::EffectData>(
            &qh,
            1..=1,
            crate::wayland::EffectData,
        ) {
            Ok(manager) => {
                let effect = manager.get_background_effect(
                    layer.wl_surface(),
                    &qh,
                    crate::wayland::EffectData,
                );
                manager.destroy();
                Some(effect)
            }
            Err(_) => None,
        }
    } else {
        None
    };

    // First commit without a buffer to make the compositor send configure
    layer.commit();

    let mut event_loop =
        smithay_client_toolkit::reexports::calloop::EventLoop::<Overlay>::try_new()?;
    WaylandSource::new(conn, event_queue).insert(event_loop.handle())?;

    // Subtitle channel
    let (tx, rx) = channel::channel::<String>();
    event_loop
        .handle()
        .insert_source(rx, |event, _, app| crate::overlay::on_message(event, app))
        .map_err(|e| anyhow::anyhow!("注册字幕通道失败: {e}"))?;

    let text_buffer = Buffer::new(
        &mut font_system,
        Metrics::new(cfg.font_size, cfg.font_size * LINE_RATIO),
    );

    let side_margin = cfg.margin_x;
    let default_ms = cfg.duration;
    let typing_enabled = cfg.typewriter;
    let typing_speed = cfg.type_speed;
    let paper = if cfg.effect == Effect::None {
        Vec::new()
    } else {
        paper_texture()
    };
    let mut app = Overlay {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        compositor,
        shm,
        layer,
        effect,
        blur_region: None,
        blur_on: false,
        cfg,
        quiet: args.quiet,
        font_family,
        bar_argb: premul_argb(bar_rgb, alpha),
        font_rgb,
        paper,
        pool: None,
        width: 0,
        height: 0,
        scale: 1,
        screen,
        surface_output: None,
        side_margin,
        configured: false,
        shown: false,
        deadline: None,
        dirty: false,
        stopped: false,
        queue: std::collections::VecDeque::new(),
        typing: Typing {
            enabled: typing_enabled,
            speed_ms: typing_speed,
            ..Typing::default()
        },
        current_ms: default_ms,
        remaining: None,
        paused: false,
        fade: 0.0,
        fade_target: 0.0,
        fade_from: 0.0,
        fade_start: None,
        text: String::new(),
        shaped: Shaped {
            dirty: true,
            ..Shaped::default()
        },
        scroll: 0,
        follow: true,
        last_frame: Instant::now(),
        font_system,
        swash: SwashCache::new(),
        text_buffer,
    };

    if args.stdin {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
    }
    spawn_socket(tx, &args.socket)?;

    // Main loop: sleep until the deadline; tick at ~60fps while animating
    loop {
        let now = Instant::now();
        let mut sleep = app.deadline.map_or(Duration::from_secs(3600), |d| {
            d.saturating_duration_since(now)
        });
        if app.animating() {
            sleep = sleep.min(FRAME_INTERVAL);
        }
        if !app.paused
            && let Some(next) = app.typing.next
        {
            // Type at most once per 8ms so a 1ms speed doesn't spin
            let delay = next.saturating_duration_since(now).max(TYPE_MIN_TICK);
            sleep = sleep.min(delay);
        }
        event_loop.dispatch(Some(sleep), &mut app)?;
        app.tick_fade();
        app.tick_type();
        if app.deadline.is_some_and(|d| Instant::now() >= d) {
            app.advance();
        }
        app.render_if_dirty();
        if app.stopped {
            break;
        }
    }
    Ok(())
}

fn initial_size(cfg: &Config, screen: Option<(u32, u32)>) -> (u32, u32) {
    let line = (cfg.font_size * LINE_RATIO + 2.0 * cfg.font_size * PAD_Y_RATIO).ceil() as u32;
    let width = match cfg.width {
        Dim::Auto => 0, // Let the compositor use full width first, then shrink to the text width
        Dim::Px(w) => w.max(1),
        Dim::Percent(p) => {
            screen.map_or(0, |(w, _)| ((w as f32 * p / 100.0).round() as u32).max(1))
        }
    };
    let height = match cfg.height {
        Dim::Auto => line,
        Dim::Px(h) => h.max(1),
        Dim::Percent(p) => screen.map_or(line, |(_, h)| {
            ((h as f32 * p / 100.0).round() as u32).max(1)
        }),
    };
    (width, height.max(1))
}
