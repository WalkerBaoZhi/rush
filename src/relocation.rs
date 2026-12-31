//! A private datagram per interactive job. Only the parent changes directory.
use nix::fcntl::{OFlag, OpenHow, ResolveFlag, open, openat2};
use serde::{Deserialize, Serialize};
use std::{
    env,
    fs::{self, File},
    io,
    os::{
        fd::AsRawFd,
        unix::{fs::MetadataExt, net::UnixDatagram},
    },
    path::Path,
};

const LIMIT: usize = 20 * 1024;
type Identity = (u64, u64);
fn identity(m: fs::Metadata) -> Identity {
    (m.dev(), m.ino())
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Start {
    generation: u64,
    origin: Identity,
    full: bool,
    cwd: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    start: Start,
    pub target: String,
    id: Identity,
}
pub struct Channel {
    start: Start,
    socket: UnixDatagram,
    grants: UnixDatagram,
}
pub struct Interactive {
    pub grants: Vec<String>,
    pub snapshot: crate::context::Context,
    pub channel: Channel,
}

pub fn valid(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 4095
        && !crate::context::sensitive(path)
        && !path.chars().any(
            |c| matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'|'\u{2028}'|'\u{2029}'),
        )
        && path.split('/').all(|s| {
            matches!(s, "." | "..")
                || (!s.starts_with('.')
                    && ![
                        "credential",
                        "id_rsa",
                        "id_ed25519",
                        "private_key",
                        ".key",
                        ".pem",
                        ".p12",
                        ".pfx",
                        ".env",
                    ]
                    .iter()
                    .any(|p| s.to_ascii_lowercase().contains(p)))
        })
}
impl Start {
    fn current(generation: u64, full: bool) -> Option<Self> {
        let cwd = env::current_dir()
            .ok()?
            .into_os_string()
            .into_string()
            .ok()?;
        Some(Self {
            generation,
            full,
            cwd,
            origin: identity(fs::metadata(".").ok()?),
        })
    }
    fn resolve(&self, path: &str) -> Option<(Request, File)> {
        if !valid(path) || !valid(&self.cwd) {
            return None;
        }
        let mut flags = ResolveFlag::RESOLVE_NO_SYMLINKS;
        let mut p = Path::new(path);
        if !self.full {
            flags |= ResolveFlag::RESOLVE_BENEATH | ResolveFlag::RESOLVE_NO_XDEV;
            if p.is_absolute() {
                p = p.strip_prefix(&self.cwd).ok()?;
            }
        }
        let root = open(
            ".",
            OFlag::O_PATH | OFlag::O_CLOEXEC,
            nix::sys::stat::Mode::empty(),
        )
        .ok()?;
        let how = OpenHow::new()
            .flags(OFlag::O_DIRECTORY | OFlag::O_PATH | OFlag::O_CLOEXEC)
            .resolve(flags);
        let file = File::from(
            openat2(
                &root,
                if p.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    p
                },
                how,
            )
            .ok()?,
        );
        let physical = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()?;
        let target = physical.to_str()?;
        if !valid(target)
            || !physical.is_absolute()
            || (!self.full && !physical.starts_with(&self.cwd))
        {
            return None;
        }
        Some((
            Request {
                start: self.clone(),
                target: target.into(),
                id: identity(file.metadata().ok()?),
            },
            file,
        ))
    }
}
impl Channel {
    pub fn pair(generation: u64, full: bool) -> io::Result<Option<(Self, Self)>> {
        let Some(start) = Start::current(generation, full) else {
            return Ok(None);
        };
        // Rust creates both endpoints CLOEXEC. One packet avoids a pipe-capacity
        // deadlock while the parent waits for the child to exit.
        let (x, y) = UnixDatagram::pair()?;
        x.set_nonblocking(true)?;
        y.set_nonblocking(true)?;
        let (a, b) = UnixDatagram::pair()?;
        a.set_nonblocking(true)?;
        b.set_nonblocking(true)?;
        Ok(Some((
            Self {
                start: start.clone(),
                socket: a,
                grants: x,
            },
            Self {
                start,
                socket: b,
                grants: y,
            },
        )))
    }
    // The parent invalidates inherited permissions even if the job is stopped.
    pub fn invalidate(&self) {
        let _ = self.grants.send(&[1]);
    }
    pub fn monitor(&self) -> io::Result<UnixDatagram> {
        self.grants.try_clone()
    }
    pub fn active(socket: &UnixDatagram) -> bool {
        let mut fd = nix::poll::PollFd::new(
            std::os::fd::AsFd::as_fd(socket),
            nix::poll::PollFlags::POLLIN,
        );
        matches!(nix::poll::poll(std::slice::from_mut(&mut fd), 0u8), Ok(0))
    }
    pub fn publish(&self, keys: &[String]) -> io::Result<()> {
        self.grants.send(&serde_json::to_vec(keys)?)?;
        Ok(())
    }
    pub fn collect(&self, generation: u64, keys: &mut Vec<String>) {
        let mut packet = [0; 10000];
        if Start::current(generation, self.start.full).as_ref() == Some(&self.start)
            && let Ok(n) = self.grants.recv(&mut packet)
            && let Ok(new) = serde_json::from_slice::<Vec<String>>(&packet[..n])
            && new.len() <= 128
            && new
                .iter()
                .all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            for key in new {
                if keys.len() < 128 && !keys.contains(&key) {
                    keys.push(key)
                }
            }
        }
    }
    pub fn propose(&self, path: &str) -> Option<Request> {
        if Start::current(self.start.generation, self.start.full)? != self.start {
            return None;
        }
        Some(self.start.resolve(path)?.0)
    }
    pub fn send(&self, r: &Request) -> io::Result<()> {
        let data = serde_json::to_vec(r)?;
        if data.len() > LIMIT {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.socket.send(&data)?;
        Ok(())
    }
    pub fn receive(self, generation: u64) -> Result<Option<(File, String)>, &'static str> {
        let mut buf = [0; LIMIT + 1];
        let invalid = "目录请求无效或目标已改变";
        let n = match self.socket.recv(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            x => x.map_err(|_| invalid)?,
        };
        if n > LIMIT
            || !matches!(self.socket.recv(&mut [0]),Err(e) if e.kind()==io::ErrorKind::WouldBlock)
        {
            return Err(invalid);
        }
        let r: Request = serde_json::from_slice(&buf[..n]).map_err(|_| invalid)?;
        if r.start != self.start {
            return Err(invalid);
        }
        if Start::current(generation, self.start.full).as_ref() != Some(&self.start) {
            return Err("目录请求已过期，保留当前目录");
        }
        let (fresh, file) = self.start.resolve(&r.target).ok_or(invalid)?;
        if fresh.target != r.target || fresh.id != r.id {
            return Err(invalid);
        }
        Ok(Some((file, r.target)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn pair(full: bool) -> (Channel, Channel) {
        Channel::pair(3, full).unwrap().unwrap()
    }

    #[test]
    fn boundaries_and_replacement() {
        let root = env::current_dir()
            .unwrap()
            .join(format!("rush-r3-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let sub = root.join("sub");
        let path = sub.to_str().unwrap();
        fs::create_dir(&sub).unwrap();
        symlink("sub", root.join("link")).unwrap();
        let (_, c) = pair(false);
        for bad in [
            "..",
            "/",
            "Cargo.toml",
            ".git",
            "credential",
            "private_key",
            "a.PEM",
            "id_rsa",
            "token",
            "password",
        ] {
            assert!(c.propose(bad).is_none(), "{bad}");
        }
        assert!(c.propose("./").is_some());
        assert!(pair(true).1.propose("..").is_some());
        for full in [false, true] {
            assert!(
                pair(full)
                    .1
                    .propose(root.join("link").to_str().unwrap())
                    .is_none()
            );
            let (parent, child) = pair(full);
            child.send(&child.propose(path).unwrap()).unwrap();
            let saved = root.join("saved");
            fs::rename(&sub, &saved).unwrap();
            if full {
                symlink("saved", &sub).unwrap()
            } else {
                fs::create_dir(&sub).unwrap()
            }
            assert!(parent.receive(3).is_err());
            if full {
                fs::remove_file(&sub).unwrap()
            } else {
                fs::remove_dir(&sub).unwrap()
            }
            fs::rename(saved, &sub).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn suspended_job_loses_session_on_directory_change() {
        let (parent, child) = pair(false);
        let monitor = child.monitor().unwrap();
        assert!(Channel::active(&monitor));
        parent.invalidate();
        assert!(!Channel::active(&monitor));
        assert!(!Channel::active(&monitor));
        child.publish(&["a".repeat(64)]).unwrap();
        let mut keys = vec![];
        parent.collect(4, &mut keys);
        assert!(keys.is_empty());
    }

    #[test]
    fn bounded_and_bound_to_job() {
        for bytes in [vec![0; LIMIT + 1], b"{}".to_vec(), vec![]] {
            let (parent, child) = pair(false);
            child.socket.send(&bytes).unwrap();
            assert!(parent.receive(3).is_err());
        }
        for case in 0..7 {
            let (parent, child) = pair(false);
            let mut r = child.propose(".").unwrap();
            match case {
                0 => r.start.full = true,
                1 => r.start.origin.1 ^= 1,
                2 => r.id.0 ^= 1,
                3 => r.target.push('\0'),
                4 => r.target.push_str("/."),
                5 => child.send(&r).unwrap(),
                _ => {}
            }
            child.send(&r).unwrap();
            assert!(parent.receive(if case == 6 { 4 } else { 3 }).is_err());
        }
    }
}
