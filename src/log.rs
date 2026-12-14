use super::{Data, copy, millis};
use libc as c;
use std::{
    fmt::{self, Write},
    sync::OnceLock,
};

struct Config {
    agent: [u8; 256],
    path: [u8; c::PATH_MAX as usize],
}
static CONFIG: OnceLock<Config> = OnceLock::new();
pub(super) unsafe fn configure() -> bool {
    let mut cfg = Config {
        agent: [0; 256],
        path: [0; c::PATH_MAX as usize],
    };
    unsafe {
        let id = c::getenv(c"AGENT_UUID".as_ptr());
        let path = c::getenv(c"AGENT_LOG".as_ptr());
        copy(
            &mut cfg.agent,
            if id.is_null() {
                c"unknown".as_ptr()
            } else {
                id
            },
        );
        if !path.is_null() && c::strlen(path) >= cfg.path.len() {
            return false;
        }
        copy(
            &mut cfg.path,
            if path.is_null() {
                c"/var/log/agents.log".as_ptr()
            } else {
                path
            },
        );
    }
    CONFIG.set(cfg).is_ok()
}

// Each input byte expands to at most six ASCII bytes.
struct Line<const N: usize> {
    bytes: [u8; N],
    len: usize,
}
impl<const N: usize> Default for Line<N> {
    fn default() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }
}
impl<const N: usize> Write for Line<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = self.len + s.len();
        self.bytes
            .get_mut(self.len..end)
            .ok_or(fmt::Error)?
            .copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}
fn escape(out: &mut impl Write, bytes: &[u8]) -> fmt::Result {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    for chunk in bytes[..end].utf8_chunks() {
        for ch in chunk.valid().chars() {
            match ch {
                '"' | '\\' => write!(out, "\\{ch}")?,
                '\0'..='\x1f' => write!(out, "\\u00{:02x}", ch as u8)?,
                _ => out.write_char(ch)?,
            }
        }
        for b in chunk.invalid() {
            write!(out, "\\u00{b:02x}")?
        }
    }
    Ok(())
}
// Avoid libc timezone locks after fork.
fn timestamp(out: &mut impl Write, t: i64) -> fmt::Result {
    let mut days = t / 86400;
    let mut year = 1970;
    let mut months = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    loop {
        let leap = i64::from(year % 4 == 0 && (year % 100 != 0 || year % 400 == 0));
        if days < 365 + leap {
            months[1] += leap;
            break;
        }
        days -= 365 + leap;
        year += 1;
    }
    let mut month = 1;
    for length in months {
        if days < length {
            break;
        }
        days -= length;
        month += 1;
    }
    write!(
        out,
        "{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}Z",
        days + 1,
        t / 3600 % 24,
        t / 60 % 60,
        t % 60
    )
}
fn format_line(out: &mut impl Write, agent: &[u8], d: &Data, status: i32) -> fmt::Result {
    out.write_str("{\"agent_id\":\"")?;
    escape(out, agent)?;
    write!(
        out,
        "\",\"time_elapsed\":{},\"command\":\"",
        millis() - d.start
    )?;
    escape(out, &d.command)?;
    out.write_str("\",\"arg\":\"")?;
    escape(out, &d.args)?;
    out.write_str("\",\"timestamp\":\"")?;
    timestamp(out, d.utc)?;
    writeln!(out, "\",\"status_code\":{status}}}")
}
pub(super) fn emit(d: &Data, status: i32) {
    let Some(cfg) = CONFIG.get() else { return };
    let mut line = Line::<{ 6 * (256 + 256 + 2048) + 256 }>::default();
    if format_line(&mut line, &cfg.agent, d, status).is_err() {
        return;
    }
    unsafe {
        let fd = c::open(
            cfg.path.as_ptr().cast(),
            c::O_WRONLY | c::O_CREAT | c::O_APPEND | c::O_CLOEXEC | c::O_NOFOLLOW | c::O_NONBLOCK,
            0o600,
        );
        if fd >= 0 {
            while c::write(fd, line.bytes.as_ptr().cast(), line.len) < 0
                && *c::__errno_location() == c::EINTR
            {}
            c::close(fd);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn escaped_bytes() {
        let mut s = String::new();
        escape(&mut s, b"\x01\xff\xe2\x98\x83\xe2\x98\0ignored").unwrap();
        assert_eq!(s, "\\u0001\\u00ff☃\\u00e2\\u0098");
    }
    #[test]
    fn leap_day() {
        let mut s = String::new();
        timestamp(&mut s, 951782400).unwrap();
        assert_eq!(s, "2000-02-29T00:00:00Z");
    }
}
