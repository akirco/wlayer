//! Command-line argument parsing.

/// Default socket path shared by the daemon and the client commands.
pub const DEFAULT_SOCKET: &str = "/tmp/overlay.sock";

pub struct Args {
    pub hold: bool,
    pub socket: String,
    pub output: Option<String>,
    pub stdin: bool,
    /// Suppress per-subtitle receive logs
    pub quiet: bool,
}

const HELP: &str = "\
wlayer - Wayland subtitle overlay

Usage: wlayer [--hold] [--socket <path>] [--output <name|all>] [--stdin] [--quiet]

  --hold               Keep subtitles visible; otherwise hide after the configured duration
  --socket <path>      Unix socket for subtitle input (default /tmp/overlay.sock)
  --output <name>      Target output (e.g. eDP-1); all = broadcast to every output
  --stdin              Also read subtitles line by line from stdin
  --quiet, -q          Suppress per-subtitle receive logs
  -h, --help           Show this help

Client:
  wlayer send \"text\"             Send one line (reads stdin if the argument is - or omitted)
  wlayer hide|pause|resume|flush  Control playback
  wlayer status                   Check whether it is running

Protocol:
  Plain text = enqueue; \"3s|text\" sets the duration for that item;
  :pause / :resume / :clear / :flush control commands

Typewriter mode (append + reveal):
  :type [ms]        Enable, optionally setting the per-character delay (ms; 0 = instant)
  :type off         Disable; reveal any remaining text immediately
  :speed <ms>       Change the per-character delay
  :done / :finish   Reveal all remaining text and start the timer
  :nl               Append a newline
  :scroll top|bottom|up [n]|down [n]  Scroll by lines (default 1)
  :follow           Follow the newest content again
  \\n / \\t / \\\\ in the body expand to newline, tab, and backslash
  With width=\"auto\", typewriter mode fills the available width, left-aligns, and wraps

Config: $XDG_CONFIG_HOME/wlayer/config.toml, or set WLAYER_CONFIG
";

pub fn print_help() {
    print!("{HELP}");
}

/// Parse daemon arguments. `Ok(None)` means help was requested.
///
/// # Errors
///
/// Returns an error for unknown flags or a flag missing its value.
pub fn parse_args(argv: impl Iterator<Item = String>) -> anyhow::Result<Option<Args>> {
    let mut args = Args {
        hold: false,
        socket: DEFAULT_SOCKET.into(),
        output: None,
        stdin: false,
        quiet: false,
    };
    let mut it = argv.peekable();
    while let Some(arg) = it.next() {
        let value = |next: &mut std::iter::Peekable<_>, name: &str| -> anyhow::Result<String> {
            next.next()
                .ok_or_else(|| anyhow::anyhow!("{name} 缺少参数"))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return Ok(None);
            }
            "--socket" => args.socket = value(&mut it, "--socket")?,
            "--output" => args.output = Some(value(&mut it, "--output")?),
            "--stdin" => args.stdin = true,
            "--hold" => args.hold = true,
            "--quiet" | "-q" => args.quiet = true,
            other => anyhow::bail!("未知参数: {other}（用 --help 查看用法）"),
        }
    }
    Ok(Some(args))
}
