//! Overlay state machine: queue, typewriter, fade, layout, and scroll.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use cosmic_text::{Align, Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache};
use smithay_client_toolkit::compositor::{CompositorState, Region};
use smithay_client_toolkit::output::OutputState;
use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::reexports::client::protocol::wl_output;
use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use smithay_client_toolkit::shm::Shm;
use smithay_client_toolkit::shm::slot::SlotPool;

use crate::config::{Config, Dim, LINE_RATIO, PAD_X, PAD_Y_RATIO, Position};
use crate::ipc::{split_duration, unescape};

/// Redraw interval while fading (~60fps)
pub const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// Minimum tick interval in typewriter mode
pub const TYPE_MIN_TICK: Duration = Duration::from_millis(8);

/// Subtitle overlay state.
pub struct Overlay {
    pub(crate) registry_state: smithay_client_toolkit::registry::RegistryState,
    pub(crate) output_state: OutputState,
    pub(crate) compositor: CompositorState,
    pub(crate) shm: Shm,
    pub(crate) layer: LayerSurface,

    /// ext_background_effect_v1; None if the compositor lacks it or blur is off
    pub(crate) effect: Option<smithay_client_toolkit::reexports::protocols::ext::background_effect::v1::client::ext_background_effect_surface_v1::ExtBackgroundEffectSurfaceV1>,
    /// Current blur region (None = disabled; hiding leaves no blur patch)
    pub(crate) blur_region: Option<Region>,
    /// Whether blur is on (the region may be empty rather than None)
    pub(crate) blur_on: bool,

    pub(crate) cfg: Config,
    /// Suppress per-subtitle receive logs
    pub(crate) quiet: bool,
    /// Font name validated against the font database (None = default sans-serif)
    pub(crate) font_family: Option<String>,
    /// Premultiplied-alpha bar background color
    pub(crate) bar_argb: u32,
    pub(crate) font_rgb: (u8, u8, u8),
    /// 256x256 texture for paper/glass (empty when effect = none)
    pub(crate) paper: Vec<u8>,

    pub(crate) pool: Option<SlotPool>,
    /// Logical size (surface-local coordinates)
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Output scale factor (HiDPI)
    pub(crate) scale: i32,
    /// Current screen logical size (for percentage sizing)
    pub(crate) screen: Option<(u32, u32)>,
    /// Output the subtitle surface is on (updated by surface_enter)
    pub(crate) surface_output: Option<wl_output::WlOutput>,
    /// Current left/right margin (used to center fixed-width bars)
    pub(crate) side_margin: i32,
    pub(crate) configured: bool,
    /// Whether there is content and the surface is mapped
    pub(crate) shown: bool,
    /// Auto-hide deadline when not in hold mode
    pub(crate) deadline: Option<Instant>,
    /// Pending changes (deferred commit to avoid attaching a buffer before configure)
    pub(crate) dirty: bool,
    /// Set when the compositor closes the surface (or on exit); the main loop stops
    pub(crate) stopped: bool,

    /// Queued subtitles
    pub(crate) queue: VecDeque<Item>,
    /// Typewriter state
    pub(crate) typing: Typing,
    /// Display duration of the current item (for pause/resume)
    pub(crate) current_ms: u64,
    /// Remaining display time while paused
    pub(crate) remaining: Option<Duration>,
    pub(crate) paused: bool,
    /// Current opacity (fade in/out)
    pub(crate) fade: f32,
    pub(crate) fade_target: f32,
    pub(crate) fade_from: f32,
    pub(crate) fade_start: Option<Instant>,

    pub(crate) text: String,
    /// Most recent shaping result
    pub(crate) shaped: Shaped,
    /// Current scroll offset (physical pixels; 0 = top)
    pub(crate) scroll: i32,
    /// Follow new content (typewriter mode follows the bottom by default)
    pub(crate) follow: bool,
    /// Last fade tick time
    pub(crate) last_frame: Instant,
    pub(crate) font_system: FontSystem,
    pub(crate) swash: SwashCache,
    pub(crate) text_buffer: Buffer,
}

/// One queued subtitle.
pub(crate) struct Item {
    text: String,
    pub(crate) duration: Option<u64>,
}

/// Cached shaping result to avoid re-shaping in layout()/draw().
#[derive(Default)]
pub(crate) struct Shaped {
    pub(crate) width: u32,
    pub(crate) scale: i32,
    pub(crate) lines: f32,
    pub(crate) line_h: f32,
    pub(crate) text_w: f32,
    pub(crate) dirty: bool,
}

/// Runtime state for typewriter mode.
#[derive(Default)]
pub(crate) struct Typing {
    pub(crate) enabled: bool,
    /// Delay per character (ms)
    pub(crate) speed_ms: u64,
    /// Characters not yet revealed
    pub(crate) pending: VecDeque<char>,
    /// Next reveal time
    pub(crate) next: Option<Instant>,
    /// Whether the current content is fully revealed
    pub(crate) done: bool,
    /// How long to stay after reveal (the last `3s|` overrides the config)
    pub(crate) duration: Option<u64>,
}

impl Overlay {
    pub(crate) fn px(&self, logical: u32) -> u32 {
        logical * self.scale.max(1) as u32
    }

    fn line_h(&self) -> f32 {
        self.cfg.font_size * LINE_RATIO
    }

    pub(crate) fn pad_y(&self) -> f32 {
        self.cfg.font_size * PAD_Y_RATIO
    }

    /// Logical height of a one-line bar
    fn one_line_h(&self) -> u32 {
        (self.line_h() + 2.0 * self.pad_y()).ceil() as u32
    }

    /// Initial height before any text
    pub(crate) fn init_h(&self) -> u32 {
        match self.cfg.height {
            Dim::Px(h) => h.max(1),
            Dim::Percent(p) => self.screen.map_or_else(
                || self.one_line_h(),
                |(_, h)| ((h as f32 * p / 100.0).round() as u32).max(1),
            ),
            Dim::Auto => self.one_line_h(),
        }
    }

    /// Initial width before any text; 0 = let the compositor choose (full available width)
    pub(crate) fn init_w(&self) -> u32 {
        match self.cfg.width {
            Dim::Px(w) => w.max(1),
            Dim::Percent(p) => self
                .screen
                .map_or(0, |(w, _)| ((w as f32 * p / 100.0).round() as u32).max(1)),
            Dim::Auto => 0,
        }
    }

    /// Shape text for the current physical width; returns (lines, line height in physical px).
    /// Reuse the cached result when text, width, and scale are unchanged.
    pub(crate) fn shape(&mut self, phys_w: u32) -> (f32, f32) {
        let scale = self.scale.max(1);
        if !self.shaped.dirty && self.shaped.width == phys_w && self.shaped.scale == scale {
            return (self.shaped.lines, self.shaped.line_h);
        }

        let scale_f = scale as f32;
        let line_h = self.line_h() * scale_f;
        let avail = (phys_w as f32 - 2.0 * PAD_X * scale_f).max(1.0);
        let attrs = match self.font_family.as_deref() {
            Some(name) => Attrs::new().family(Family::Name(name)),
            None => Attrs::new(),
        };
        // Left-align in typewriter mode so lines don't shift as characters are added
        let align = if self.typing.enabled {
            Align::Left
        } else {
            Align::Center
        };
        self.text_buffer
            .set_metrics(Metrics::new(self.cfg.font_size * scale_f, line_h));
        self.text_buffer.set_size(Some(avail), None);
        self.text_buffer
            .set_text(&self.text, &attrs, Shaping::Advanced, Some(align));
        self.text_buffer
            .shape_until_scroll(&mut self.font_system, false);

        let mut lines = 0u32;
        let mut text_w = 0.0f32;
        for run in self.text_buffer.layout_runs() {
            lines += 1;
            text_w = text_w.max(run.line_w);
        }
        let lines = lines.max(1) as f32;
        self.shaped = Shaped {
            width: phys_w,
            scale,
            lines,
            line_h,
            text_w,
            dirty: false,
        };
        (lines, line_h)
    }

    /// Compute the target logical size from config and text.
    pub(crate) fn layout(&mut self) -> (u32, u32) {
        let scale = self.scale.max(1) as f32;
        let screen = self.screen;
        let max_w = screen.map_or(1920, |(w, _)| {
            w.saturating_sub(2 * self.cfg.margin_x as u32).max(1)
        });

        // Shaping width: for auto, measure at the maximum width first, then shrink
        let layout_w = match self.cfg.width {
            Dim::Auto => max_w,
            Dim::Px(w) => w.max(1),
            Dim::Percent(p) => match screen {
                Some((w, _)) => ((w as f32 * p / 100.0).round() as u32).clamp(1, max_w),
                None => 0, // Screen size unknown: let the compositor use full width
            },
        };

        let (lines, line_h) = if layout_w > 0 {
            self.shape(self.px(layout_w))
        } else {
            (1.0, self.line_h() * scale)
        };

        let width = match self.cfg.width {
            // Typewriter mode fills the available width: text stays put and wraps here
            Dim::Auto if self.typing.enabled => max_w,
            Dim::Auto => {
                let text_w = self.shaped.text_w;
                // +1 to avoid landing exactly on a wrap boundary when re-shaping
                (((text_w / scale) + 2.0 * PAD_X).ceil() as u32 + 1).clamp(1, max_w)
            }
            _ => layout_w,
        };

        let height = match self.cfg.height {
            Dim::Px(h) => h.max(1),
            Dim::Percent(p) => match screen {
                Some((_, h)) => ((h as f32 * p / 100.0).round() as u32).max(1),
                None => self.one_line_h(),
            },
            Dim::Auto => {
                let want = (lines * line_h / scale) + 2.0 * self.pad_y();
                let cap = self.auto_height_cap();
                if cap > 0.0 {
                    (want.min(cap).ceil() as u32).max(self.one_line_h())
                } else {
                    want.ceil() as u32
                }
            }
        };

        (width, height.max(1))
    }

    /// Height cap for height = "auto": the smaller of the configured and available screen height.
    /// Returns 0 for no limit (when the screen size is unknown).
    fn auto_height_cap(&self) -> f32 {
        let mut cap = match self.cfg.max_height {
            Dim::Auto => 0.0,
            Dim::Px(h) => h as f32,
            Dim::Percent(p) => self.screen.map_or(0.0, |(_, h)| h as f32 * p / 100.0),
        };
        // Regardless of max_height, never exceed the space between the top/bottom margins
        if let Some((_, screen_h)) = self.screen {
            let avail = screen_h
                .saturating_sub(2 * self.cfg.margin as u32)
                .max(self.one_line_h()) as f32;
            cap = if cap > 0.0 { cap.min(avail) } else { avail };
        }
        cap
    }

    /// Maximum scroll offset for the current content (physical pixels).
    fn max_scroll_px(&self) -> i32 {
        let content = self.shaped.lines * self.shaped.line_h;
        let area =
            (self.px(self.height) as f32 - 2.0 * self.pad_y() * self.scale.max(1) as f32).max(1.0);
        (content - area).max(0.0) as i32
    }

    /// `:scroll top|bottom|up [n]|down [n]`
    fn scroll_cmd(&mut self, arg: &str) {
        let (dir, rest) = match arg.find(char::is_whitespace) {
            Some(i) => (&arg[..i], arg[i..].trim()),
            None => (arg, ""),
        };
        if dir.is_empty() {
            return;
        }
        let n: i32 = rest.parse::<i32>().unwrap_or(1).max(1);
        if self.shaped.dirty {
            self.reflow();
        }
        let max = self.max_scroll_px();
        let line = (self.line_h() * self.scale.max(1) as f32) as i32;
        if dir.eq_ignore_ascii_case("top") {
            self.follow = false;
            self.scroll = 0;
        } else if dir.eq_ignore_ascii_case("bottom") {
            self.follow = true;
            self.scroll = max;
        } else if dir.eq_ignore_ascii_case("up") {
            if self.follow {
                self.scroll = max;
            }
            self.follow = false;
            self.scroll = (self.scroll - n * line).max(0);
        } else if dir.eq_ignore_ascii_case("down") {
            if self.follow {
                self.scroll = max;
            }
            self.follow = false;
            self.scroll = (self.scroll + n * line).min(max);
        } else if !self.quiet {
            eprintln!("[overlay] 未知滚动方向: {dir}");
        }
        self.dirty = true;
    }

    /// Request a new size. For fixed widths, adjust the side margins to center the bar.
    fn request_size(&mut self, width: u32, height: u32) {
        let top = self.cfg.position == Position::Top;
        let side = match (width, self.screen) {
            (0, _) => self.cfg.margin_x,
            (w, Some((screen_w, _))) => {
                (screen_w.saturating_sub(w) / 2).max(self.cfg.margin_x as u32) as i32
            }
            (_, None) => self.cfg.margin_x,
        };

        if side != self.side_margin {
            self.side_margin = side;
            self.layer.set_margin(
                if top { self.cfg.margin } else { 0 },
                side,
                if top { 0 } else { self.cfg.margin },
                side,
            );
        }

        if width != self.width || height != self.height {
            self.layer.set_size(width, height);
        }
    }

    /// Refresh the screen logical size from the surface's output.
    pub(crate) fn refresh_screen(&mut self) {
        let Some(output) = self.surface_output.clone() else {
            return;
        };
        if let Some((w, h)) = self
            .output_state
            .info(&output)
            .and_then(|info| info.logical_size)
        {
            self.screen = Some((w.max(1) as u32, h.max(1) as u32));
        }
    }

    /// Recompute and request the size after a screen or scale change.
    pub(crate) fn reflow(&mut self) {
        if !self.configured || self.text.is_empty() {
            return;
        }
        let (width, height) = self.layout();
        self.request_size(width, height);
        self.dirty = true;
    }

    /// On receiving a subtitle: size the bar from the line count and request it (redraw in the same commit). Only records before configure.
    fn show(&mut self) {
        self.shown = true;
        self.start_fade(1.0);
        if self.configured && !self.text.is_empty() {
            let (width, height) = self.layout();
            self.request_size(width, height);
        }
    }

    /// Hide by fading to fully transparent (not attach(None), which unmaps the layer surface).
    fn hide(&mut self) {
        self.deadline = None;
        self.shown = false;
        self.start_fade(0.0);
    }

    /// Start fading. Jumps immediately when `fade_ms = 0`.
    fn start_fade(&mut self, target: f32) {
        self.fade_target = target;
        if self.cfg.fade_ms == 0 {
            self.fade = target;
            self.fade_start = None;
        } else {
            self.fade_from = self.fade;
            self.fade_start = Some(Instant::now());
        }
        self.dirty = true;
    }

    pub(crate) fn animating(&self) -> bool {
        self.fade_start.is_some()
    }

    /// Advance the fade; redraws are limited to ~60fps.
    /// Advance toward the next expected draw time so a delayed draw doesn't fall behind.
    pub(crate) fn tick_fade(&mut self) {
        let Some(start) = self.fade_start else {
            return;
        };
        let now = Instant::now();
        if now.saturating_duration_since(self.last_frame) < FRAME_INTERVAL {
            return;
        }
        self.last_frame = now;
        let ahead = now + FRAME_INTERVAL;
        let t = ahead.saturating_duration_since(start).as_millis() as f32
            / self.cfg.fade_ms.max(1) as f32;
        if t >= 1.0 {
            self.fade = self.fade_target;
            self.fade_start = None;
        } else {
            self.fade = self.fade_from + (self.fade_target - self.fade_from) * t;
        }
        self.dirty = true;
    }

    /// Handle one line: a command or a subtitle.
    fn handle_line(&mut self, mut line: String) {
        if line.ends_with('\r') {
            let n = line.trim_end_matches('\r').len();
            line.truncate(n);
        }
        if line.trim().is_empty() {
            self.clear();
            return;
        }
        if let Some(cmd) = line.trim().strip_prefix(':') {
            let cmd = cmd.trim();
            let (name, arg) = match cmd.find(char::is_whitespace) {
                Some(i) => (&cmd[..i], cmd[i..].trim()),
                None => (cmd, ""),
            };
            if name.eq_ignore_ascii_case("pause") {
                self.pause();
            } else if name.eq_ignore_ascii_case("resume") {
                self.resume();
            } else if name.eq_ignore_ascii_case("clear") || name.eq_ignore_ascii_case("hide") {
                self.clear();
            } else if name.eq_ignore_ascii_case("flush") {
                self.flush();
            } else if name.eq_ignore_ascii_case("type") {
                self.set_typing(arg);
            } else if name.eq_ignore_ascii_case("speed") {
                self.set_type_speed(arg);
            } else if name.eq_ignore_ascii_case("done") || name.eq_ignore_ascii_case("finish") {
                self.type_finish();
            } else if name.eq_ignore_ascii_case("nl") {
                if self.typing.enabled {
                    self.type_append("\n", None);
                }
            } else if name.eq_ignore_ascii_case("scroll") {
                self.scroll_cmd(arg);
            } else if name.eq_ignore_ascii_case("follow") {
                self.follow = true;
                self.dirty = true;
            } else if !self.quiet {
                eprintln!("[overlay] 未知命令: {cmd}");
            }
            return;
        }

        let (duration, offset) = split_duration(&line);
        if line[offset..].trim().is_empty() {
            return;
        }
        if !self.quiet {
            eprintln!("[overlay] recv: {:?}", &line[offset..]);
        }
        if self.typing.enabled {
            // Typewriter mode: append to current content; \n / \t are explicit breaks
            let text = unescape(&line[offset..]);
            self.type_append(&text, duration);
            return;
        }
        // Drop the "3s|" prefix and reuse the channel's String as the body without copying
        line.drain(..offset);
        self.queue.push_back(Item {
            text: line,
            duration,
        });
        self.maybe_advance();
    }

    /// Play the next item if nothing is showing (or the current one expired).
    fn maybe_advance(&mut self) {
        if self.paused {
            return;
        }
        if self.deadline.is_none_or(|d| Instant::now() >= d) {
            self.advance();
        }
    }

    pub(crate) fn advance(&mut self) {
        if self.paused {
            return;
        }
        match self.queue.pop_front() {
            Some(item) => {
                self.text = item.text;
                self.shaped.dirty = true;
                self.scroll = 0;
                // Normal subtitles start at the top; only typewriter mode follows the tail
                self.follow = false;
                self.current_ms = item.duration.unwrap_or(self.cfg.duration).max(100);
                self.deadline = Some(Instant::now() + Duration::from_millis(self.current_ms));
                self.remaining = None;
                self.show();
            }
            None => {
                self.deadline = None;
                // In hold mode, stay on the last item when the queue is empty
                if !self.cfg.hold {
                    self.hide();
                }
            }
        }
    }

    /// Append text and start/continue typing.
    fn type_append(&mut self, chunk: &str, duration: Option<u64>) {
        if chunk.is_empty() {
            return;
        }
        let now = Instant::now();
        let live = self.shown
            && (self.cfg.hold
                || self.typing.next.is_some()
                || !self.typing.pending.is_empty()
                || self.deadline.is_some_and(|d| now < d));
        if !live {
            // Previous item is hidden/finished: start a new one
            self.text.clear();
            self.typing.pending.clear();
            self.typing.done = false;
            self.typing.duration = None;
            self.typing.next = None;
            self.shown = true;
            self.scroll = 0;
            self.follow = true;
            self.start_fade(1.0);
            self.shaped.dirty = true;
        }
        if let Some(ms) = duration {
            self.typing.duration = Some(ms);
        }
        self.deadline = None;
        self.remaining = None;
        self.typing.done = false;
        self.typing.pending.extend(chunk.chars());
        if self.typing.next.is_none() {
            self.typing.next = Some(now);
        }
        self.tick_type();
    }

    /// Advance the typewriter; re-layout at most once per frame, even at high speed.
    pub(crate) fn tick_type(&mut self) {
        if !self.typing.enabled || self.paused {
            return;
        }
        let Some(mut next) = self.typing.next else {
            return;
        };
        let now = Instant::now();
        if now < next {
            return;
        }

        let speed = Duration::from_millis(self.typing.speed_ms);
        let mut changed = false;
        loop {
            let Some(ch) = self.typing.pending.pop_front() else {
                self.typing.next = None;
                if !self.typing.done {
                    self.typing.done = true;
                    self.start_typing_deadline();
                }
                break;
            };
            self.text.push(ch);
            changed = true;
            if speed.is_zero() {
                continue;
            }
            next += speed;
            if next > now {
                break;
            }
        }
        self.typing.next = if self.typing.pending.is_empty() {
            None
        } else {
            Some(next)
        };
        if changed {
            self.shaped.dirty = true;
            self.reflow();
        }
    }

    /// Reveal the remaining content immediately and start the auto-hide timer.
    fn type_finish(&mut self) {
        if !self.typing.enabled {
            return;
        }
        let mut changed = false;
        while let Some(ch) = self.typing.pending.pop_front() {
            self.text.push(ch);
            changed = true;
        }
        self.typing.next = None;
        if changed {
            self.shaped.dirty = true;
            self.reflow();
        }
        if !self.typing.done {
            self.typing.done = true;
            self.start_typing_deadline();
        }
    }

    fn start_typing_deadline(&mut self) {
        let ms = self.typing.duration.unwrap_or(self.cfg.duration).max(100);
        self.current_ms = ms;
        self.deadline = if self.cfg.hold {
            None
        } else {
            Some(Instant::now() + Duration::from_millis(ms))
        };
    }

    /// `:type [ms]` / `:type off`
    fn set_typing(&mut self, arg: &str) {
        if arg.eq_ignore_ascii_case("off") {
            self.type_finish();
            self.typing.enabled = false;
            self.shaped.dirty = true;
            self.reflow();
            return;
        }
        if !arg.is_empty() {
            match arg.parse::<u64>() {
                Ok(ms) => self.typing.speed_ms = ms.min(2000),
                Err(_) => {
                    if !self.quiet {
                        eprintln!("[overlay] 无效的 type 参数: {arg}");
                    }
                    return;
                }
            }
        }
        self.typing.enabled = true;
        self.queue.clear();
        self.deadline = None;
        self.remaining = None;
        self.typing.done = false;
        self.shaped.dirty = true;
        self.reflow();
        if self.typing.next.is_none() && !self.typing.pending.is_empty() {
            self.typing.next = Some(Instant::now());
        }
    }

    /// `:speed <ms>`
    fn set_type_speed(&mut self, arg: &str) {
        match arg.parse::<u64>() {
            Ok(ms) => {
                self.typing.speed_ms = ms.min(2000);
                if self.typing.next.is_some() {
                    self.typing.next = Some(Instant::now());
                }
            }
            Err(_) => {
                if !self.quiet {
                    eprintln!("[overlay] 无效的 speed 参数: {arg}");
                }
            }
        }
    }

    fn pause(&mut self) {
        if self.paused {
            return;
        }
        self.paused = true;
        self.remaining = self
            .deadline
            .map(|d| d.saturating_duration_since(Instant::now()));
        self.deadline = None;
    }

    fn resume(&mut self) {
        if !self.paused {
            return;
        }
        self.paused = false;
        if self.typing.enabled && (self.typing.next.is_some() || !self.typing.pending.is_empty()) {
            self.typing.next = Some(Instant::now());
        } else if self.shown {
            let ms = self
                .remaining
                .take()
                .map_or(self.current_ms, |r| r.as_millis() as u64);
            self.deadline = Some(Instant::now() + Duration::from_millis(ms.max(1)));
        } else {
            self.maybe_advance();
        }
    }

    /// Drop the queue and unrevealed content; end the current item here.
    fn flush(&mut self) {
        self.queue.clear();
        if self.typing.enabled && !self.typing.done {
            self.typing.pending.clear();
            self.typing.next = None;
            self.typing.done = true;
            self.start_typing_deadline();
        }
    }

    fn clear(&mut self) {
        self.queue.clear();
        self.typing.pending.clear();
        self.typing.next = None;
        self.typing.done = false;
        self.scroll = 0;
        self.follow = true;
        self.paused = false;
        self.remaining = None;
        self.hide();
    }

    /// Draw pending changes and commit.
    pub(crate) fn render_if_dirty(&mut self) {
        if self.dirty && self.configured {
            self.draw();
        }
        self.dirty = false;
    }
}

/// Handle one line: a command or a subtitle.
pub fn on_message(event: channel::Event<String>, app: &mut Overlay) {
    match event {
        channel::Event::Msg(line) => app.handle_line(line),
        channel::Event::Closed => {}
    }
}
