//! Unix-socket IPC: daemon input, client commands, and multi-output broadcast.

use std::borrow::Cow;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::Context as _;
use smithay_client_toolkit::reexports::calloop::channel;
use smithay_client_toolkit::reexports::client::Connection;

use crate::cli::{Args, DEFAULT_SOCKET};
use crate::wayland::output_names;

/// Upper bound for a `3s|` prefix, so a malformed value can't disable auto-hide.
const MAX_ITEM_MS: u64 = 24 * 60 * 60 * 1000;

/// Expand `\n` / `\t` / `\\`; zero-copy when there is no backslash.
pub fn unescape(s: &str) -> Cow<'_, str> {
    if !s.contains('\\') {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    Cow::Owned(out)
}

/// Parse a `3s|text` / `500ms|text` prefix; returns (duration, body start byte).
pub fn split_duration(line: &str) -> (Option<u64>, usize) {
    if let Some((head, rest)) = line.split_once('|') {
        let head = head.trim();
        let (num, mul) = if let Some(n) = head.strip_suffix("ms") {
            (n, 1.0)
        } else if let Some(n) = head.strip_suffix('s') {
            (n, 1000.0)
        } else {
            return (None, 0);
        };
        if let Ok(v) = num.trim().parse::<f32>()
            && v.is_finite()
            && v > 0.0
        {
            let ms = (v * mul).min(MAX_ITEM_MS as f32) as u64;
            return (Some(ms), line.len() - rest.len());
        }
    }
    (None, 0)
}

fn bind_listener(path: &str) -> std::io::Result<UnixListener> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    UnixListener::bind(path)
}

/// Bind the input socket and forward incoming lines to the overlay.
///
/// # Errors
///
/// Returns an error if the socket cannot be bound; without it the overlay could not
/// receive any subtitles, so this is fatal.
pub fn spawn_socket(tx: channel::Sender<String>, path: &str) -> anyhow::Result<()> {
    let listener = bind_listener(path).with_context(|| format!("无法监听 {path}"))?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let tx = tx.clone();
            thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok(())
}

/// Extract --socket from client args; the rest is the content.
fn client_target(args: &[String]) -> anyhow::Result<(String, Vec<String>)> {
    let mut socket = DEFAULT_SOCKET.to_string();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if arg == "--socket" {
            socket = it
                .next()
                .ok_or_else(|| anyhow::anyhow!("--socket 缺少参数"))?
                .clone();
        } else {
            rest.push(arg.clone());
        }
    }
    Ok((socket, rest))
}

fn client_connect(path: &str) -> anyhow::Result<UnixStream> {
    UnixStream::connect(path).with_context(|| format!("连接 {path} 失败（wlayer 在运行吗？）"))
}

pub fn client_line(args: &[String], line: &str) -> anyhow::Result<()> {
    let (path, _) = client_target(args)?;
    let mut stream = client_connect(&path)?;
    writeln!(stream, "{line}")?;
    Ok(())
}

pub fn client_send(args: &[String]) -> anyhow::Result<()> {
    let (path, rest) = client_target(args)?;
    let mut stream = client_connect(&path)?;
    if rest.is_empty() || (rest.len() == 1 && rest[0] == "-") {
        let mut out = BufWriter::new(stream);
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            writeln!(out, "{line}")?;
        }
        out.flush()?;
    } else {
        writeln!(stream, "{}", rest.join(" "))?;
    }
    Ok(())
}

pub fn client_status(args: &[String]) -> anyhow::Result<()> {
    let (path, _) = client_target(args)?;
    UnixStream::connect(&path).with_context(|| format!("not running ({path})"))?;
    println!("running ({path})");
    Ok(())
}

/// --output all: spawn one child per output and forward messages to all of them.
pub fn run_broadcast(args: &Args) -> anyhow::Result<()> {
    let conn = Connection::connect_to_env()?;
    let names = output_names(&conn)?;
    if names.is_empty() {
        anyhow::bail!("没有可用输出");
    }

    let exe = std::env::current_exe()?;
    let mut socks = Vec::new();
    for (i, name) in names.iter().enumerate() {
        let sock = format!("/tmp/wlayer-{}-{i}.sock", std::process::id());
        let mut cmd = Command::new(&exe);
        cmd.arg("--socket").arg(&sock).arg("--output").arg(name);
        if args.hold {
            cmd.arg("--hold");
        }
        if args.quiet {
            cmd.arg("--quiet");
        }
        match cmd.spawn() {
            Ok(_) => socks.push(sock),
            Err(e) => eprintln!("[overlay] 启动输出 {name} 失败: {e}"),
        }
    }
    if socks.is_empty() {
        anyhow::bail!("没有成功启动任何输出");
    }

    // Wait for child sockets to become ready
    let mut ready = Vec::new();
    for _ in 0..100 {
        ready = socks
            .iter()
            .filter(|s| Path::new(s).exists())
            .cloned()
            .collect();
        if ready.len() == socks.len() {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    if ready.is_empty() {
        anyhow::bail!("子进程 socket 未就绪");
    }
    let socks = Arc::new(ready);

    let quiet = args.quiet;
    if args.stdin {
        let socks = socks.clone();
        thread::spawn(move || {
            let mut out = Broadcaster::new(socks, quiet);
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                out.send(&line);
            }
        });
    }

    let listener = bind_listener(&args.socket)?;
    eprintln!("[overlay] 广播到 {} 个输出", socks.len());
    for stream in listener.incoming().flatten() {
        let socks = socks.clone();
        thread::spawn(move || {
            let mut out = Broadcaster::new(socks, quiet);
            for line in BufReader::new(stream).lines().map_while(Result::ok) {
                out.send(&line);
            }
        });
    }
    Ok(())
}

/// Persistent broadcast connections; reconnect once on write failure instead of per message.
struct Broadcaster {
    paths: Arc<Vec<String>>,
    streams: Vec<Option<UnixStream>>,
    quiet: bool,
}

impl Broadcaster {
    fn new(paths: Arc<Vec<String>>, quiet: bool) -> Self {
        let streams = (0..paths.len()).map(|_| None).collect();
        Self {
            paths,
            streams,
            quiet,
        }
    }

    fn send(&mut self, line: &str) {
        let quiet = self.quiet;
        for (path, slot) in self.paths.iter().zip(self.streams.iter_mut()) {
            let written = match slot.as_mut() {
                Some(stream) => writeln!(stream, "{line}").is_ok(),
                None => false,
            };
            if written {
                continue;
            }

            // First send or broken connection: reconnect and retry once
            match UnixStream::connect(path) {
                Ok(mut stream) => {
                    if writeln!(stream, "{line}").is_ok() {
                        *slot = Some(stream);
                    } else {
                        *slot = None;
                    }
                }
                Err(e) => {
                    *slot = None;
                    if !quiet {
                        eprintln!("[overlay] 转发到 {path} 失败: {e}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn unescape_borrows_when_no_backslash() {
        assert!(matches!(unescape("plain"), Cow::Borrowed("plain")));
    }

    #[test]
    fn unescape_expands_known_sequences() {
        assert_eq!(unescape(r"a\nb\tc\\d"), "a\nb\tc\\d");
        // Unknown escapes are kept verbatim
        assert_eq!(unescape(r"a\qb"), r"a\qb");
        // A trailing backslash is kept
        assert_eq!(unescape("a\\"), r"a\");
    }

    #[test]
    fn split_duration_parses_seconds_and_millis() {
        assert_eq!(split_duration("3s|hello"), (Some(3000), 3));
        assert_eq!(split_duration("500ms|hi"), (Some(500), 6));
        assert_eq!(split_duration("1.5s|x"), (Some(1500), 5));
    }

    #[test]
    fn split_duration_ignores_non_prefixes() {
        assert_eq!(split_duration("hello"), (None, 0));
        assert_eq!(split_duration("abc|def"), (None, 0));
        assert_eq!(split_duration("0s|x"), (None, 0));
        assert_eq!(split_duration("inf|s|x"), (None, 0));
        assert_eq!(split_duration("|empty"), (None, 0));
    }

    #[test]
    fn split_duration_clamps_huge_values() {
        let (ms, _) = split_duration("1e30s|x");
        assert_eq!(ms, Some(MAX_ITEM_MS));
    }
}
