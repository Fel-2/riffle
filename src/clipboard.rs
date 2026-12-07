use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::utils;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Wayland,
    Xclip,
    Xsel,
    Mac,
}

impl Backend {
    fn detect() -> Option<Self> {
        let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
        let x11 = std::env::var_os("DISPLAY").is_some();
        if wayland && have("wl-copy") && have("wl-paste") {
            Some(Backend::Wayland)
        } else if x11 && have("xclip") {
            Some(Backend::Xclip)
        } else if x11 && have("xsel") {
            Some(Backend::Xsel)
        } else if have("pbcopy") && have("pbpaste") {
            Some(Backend::Mac)
        } else {
            None
        }
    }

    fn supports_mime(self) -> bool {
        matches!(self, Backend::Wayland | Backend::Xclip)
    }
}

fn have(program: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| {
            std::env::split_paths(&paths)
                .map(|dir| dir.join(program))
                .any(|path| path.is_file())
        })
        .unwrap_or(false)
}

pub fn copy_text(text: &str) -> Result<(), String> {
    let Some(backend) = Backend::detect() else {
        return utils::osc52(text).map_err(|err| {
            format!(
                "no clipboard tool installed (wl-clipboard, xclip or xsel) and OSC52 failed: {err}"
            )
        });
    };
    match write(backend, None, text.as_bytes()) {
        Ok(()) => Ok(()),
        Err(err) => utils::osc52(text)
            .map_err(|fallback| format!("{err}; OSC52 fallback failed: {fallback}")),
    }
}

pub fn copy_files(paths: &[PathBuf]) -> Result<(), String> {
    let Some(backend) = Backend::detect() else {
        return copy_text(&path_text(paths));
    };
    if !backend.supports_mime() {
        return copy_text(&path_text(paths));
    }
    let mut data = paths
        .iter()
        .map(|path| to_uri(path))
        .collect::<Vec<_>>()
        .join("\r\n");
    data.push_str("\r\n");
    write(backend, Some("text/uri-list"), data.as_bytes())
}

pub fn copy_image(png: &[u8]) -> Result<(), String> {
    let Some(backend) = Backend::detect() else {
        return Err("no clipboard tool installed (wl-clipboard or xclip)".into());
    };
    if !backend.supports_mime() {
        return Err("the available clipboard tool cannot copy images".into());
    }
    write(backend, Some("image/png"), png)
}

pub fn read_files() -> Option<(Vec<PathBuf>, bool)> {
    let backend = Backend::detect()?;
    if !backend.supports_mime() {
        return read_text_paths(backend);
    }
    if let Some(uris) = read(backend, Some("text/uri-list")) {
        let paths = parse_uris(&String::from_utf8_lossy(&uris));
        if !paths.is_empty() {
            let cut = read(backend, Some("x-special/gnome-copied-files"))
                .map(|data| String::from_utf8_lossy(&data).starts_with("cut"))
                .unwrap_or(false)
                || read(backend, Some("application/x-kde-cutselection"))
                    .map(|data| String::from_utf8_lossy(&data).trim() == "1")
                    .unwrap_or(false);
            return Some((paths, cut));
        }
    }
    if let Some(data) = read(backend, Some("x-special/gnome-copied-files")) {
        let text = String::from_utf8_lossy(&data).into_owned();
        let (head, rest) = text.split_once('\n').unwrap_or(("copy", text.as_str()));
        let paths = parse_uris(rest);
        if !paths.is_empty() {
            return Some((paths, head.trim() == "cut"));
        }
    }
    read_text_paths(backend)
}

fn read_text_paths(backend: Backend) -> Option<(Vec<PathBuf>, bool)> {
    let data = read(backend, None)?;
    let paths = paths_from_text(&String::from_utf8_lossy(&data));
    (!paths.is_empty()).then_some((paths, false))
}

fn write(backend: Backend, mime: Option<&str>, data: &[u8]) -> Result<(), String> {
    let mut cmd = match backend {
        Backend::Wayland => {
            let mut cmd = Command::new("wl-copy");
            if let Some(mime) = mime {
                cmd.arg("--type").arg(mime);
            }
            cmd
        }
        Backend::Xclip => {
            let mut cmd = Command::new("xclip");
            cmd.args(["-selection", "clipboard"]);
            if let Some(mime) = mime {
                cmd.arg("-t").arg(mime);
            }
            cmd
        }
        Backend::Xsel => {
            let mut cmd = Command::new("xsel");
            cmd.args(["--clipboard", "--input"]);
            cmd
        }
        Backend::Mac => Command::new("pbcopy"),
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|err| format!("{}: {err}", program_name(backend)))?;
    let mut stderr = child.stderr.take();
    {
        let mut stdin = child.stdin.take().ok_or("clipboard: no stdin")?;
        stdin.write_all(data).map_err(|err| err.to_string())?;
    }
    let status = child
        .wait()
        .map_err(|err| format!("{}: {err}", program_name(backend)))?;
    if status.success() {
        return Ok(());
    }
    let mut message = String::new();
    if let Some(pipe) = stderr.as_mut() {
        let _ = pipe.read_to_string(&mut message);
    }
    let stderr = message.trim();
    if stderr.is_empty() {
        Err(format!("{} exited with {status}", program_name(backend)))
    } else {
        Err(stderr.to_string())
    }
}

fn read(backend: Backend, mime: Option<&str>) -> Option<Vec<u8>> {
    if mime.is_some() && !backend.supports_mime() {
        return None;
    }
    let mut cmd = match backend {
        Backend::Wayland => {
            let mut cmd = Command::new("wl-paste");
            cmd.arg("--no-newline");
            if let Some(mime) = mime {
                cmd.arg("--type").arg(mime);
            }
            cmd
        }
        Backend::Xclip => {
            let mut cmd = Command::new("xclip");
            cmd.args(["-selection", "clipboard", "-o"]);
            if let Some(mime) = mime {
                cmd.arg("-t").arg(mime);
            }
            cmd
        }
        Backend::Xsel => {
            let mut cmd = Command::new("xsel");
            cmd.args(["--clipboard", "--output"]);
            cmd
        }
        Backend::Mac => Command::new("pbpaste"),
    };
    let output = cmd
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn program_name(backend: Backend) -> &'static str {
    match backend {
        Backend::Wayland => "wl-copy",
        Backend::Xclip => "xclip",
        Backend::Xsel => "xsel",
        Backend::Mac => "pbcopy",
    }
}

fn path_text(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn paths_from_text(text: &str) -> Vec<PathBuf> {
    let text = text.trim();
    if text.is_empty() {
        return Vec::new();
    }
    let uris = parse_uris(text);
    if !uris.is_empty() {
        return uris;
    }
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(unescape)
        .collect();
    if lines.is_empty() || !lines.iter().all(|line| Path::new(line).exists()) {
        return Vec::new();
    }
    lines.into_iter().map(PathBuf::from).collect()
}

fn unescape(input: &str) -> String {
    let quoted = input.len() >= 2
        && ((input.starts_with('"') && input.ends_with('"'))
            || (input.starts_with('\'') && input.ends_with('\'')));
    let inner = if quoted {
        &input[1..input.len() - 1]
    } else {
        input
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn parse_uris(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(uri_to_path)
        .collect()
}

fn uri_to_path(line: &str) -> Option<PathBuf> {
    let rest = line.strip_prefix("file://")?;
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(index) => &rest[index..],
        None => return None,
    };
    Some(PathBuf::from(percent_decode(path)))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = &input[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn to_uri(path: &Path) -> String {
    let text = path.to_string_lossy();
    let absolute = if text.starts_with('/') {
        text.into_owned()
    } else {
        let base = std::env::current_dir().unwrap_or_default();
        utils::absolutize(path, &base)
            .to_string_lossy()
            .into_owned()
    };
    format!("file://{}", utils::url_encode(&absolute))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_uri_lists() {
        let paths = parse_uris(
            "# comment\r\nfile:///tmp/one.txt\r\nfile://localhost/tmp/two%20words.txt\r\n",
        );
        assert_eq!(
            paths,
            vec![
                PathBuf::from("/tmp/one.txt"),
                PathBuf::from("/tmp/two words.txt")
            ]
        );
    }

    #[test]
    fn ignores_remote_uris() {
        assert!(parse_uris("https://example.com/a\nsmb://host/share").is_empty());
    }

    #[test]
    fn text_paths_must_all_exist() {
        let existing = std::env::temp_dir();
        assert_eq!(
            paths_from_text(&existing.display().to_string()),
            vec![existing.clone()]
        );
        let text = format!("{}\n/definitely/not/here", existing.display());
        assert!(paths_from_text(&text).is_empty());
    }

    #[test]
    fn escapes_shell_quoted_paths() {
        assert_eq!(unescape("/tmp/two\\ words.txt"), "/tmp/two words.txt");
        assert_eq!(unescape("'/tmp/two words.txt'"), "/tmp/two words.txt");
    }
}
