//! 仅 v2 引用。随机版本号让配置替换前后的两个值可以同时存在。
use super::{selection, storage, valid_name};

use nix::libc;
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    path::Path,
};
use toml::Table;

// 代次变化后，所有携带凭据的请求都需要当前前台的一次性授权。
// 子进程中的批准不写回父会话，切回早先的目标也不能恢复旧授权。
thread_local! {
    static CHANGED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn invalidate() {
    CHANGED.set(true);
}

pub(in crate::agent) fn changed() -> bool {
    CHANGED.get()
}

pub(in crate::agent) fn target(endpoint: &str) -> Result<String, &'static str> {
    let (uri, _) = super::endpoint(endpoint).ok_or(BAD)?;
    let authority = uri.authority().ok_or(BAD)?;
    let digest = ring::digest::digest(&ring::digest::SHA256, endpoint.as_bytes());
    let id: String = digest
        .as_ref()
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(format!(
        "{}://{} 路径已隐藏，端点摘要 {id}",
        uri.scheme_str().ok_or(BAD)?,
        authority
    ))
}

pub(super) const LIMIT: usize = 1024;
pub(super) const BAD: &str = "凭据不可用或格式无效";
pub(super) const CHOOSE: &str = "系统密钥环不可用（缺少桌面会话或内核不允许访问），请显式选择环境变量、独立 0600 文件或会话临时凭据";
const ENV_ERROR: &str = "api_key_env 请填环境变量名（如 RUSH_API_KEY），请勿填入密钥本身。请导出该变量，值须非空且仅含可见 ASCII 字符";

#[derive(PartialEq)]
pub(in crate::agent) enum Source {
    Anonymous,
    Env(String),
    File(String),
    Keyring(String),
    Session(String),
}
impl Source {
    pub(super) fn parse(table: &Table, instance: &str, local: bool) -> Result<Self, &'static str> {
        let env = table.get("api_key_env");
        let Some(value) = table.get("credential") else {
            return match env {
                None if local => Ok(Self::Anonymous),
                Some(toml::Value::String(name)) if valid_name(name) => Ok(Self::Env(name.clone())),
                _ => Err("api_key_env 应为环境变量名，仅显式回环 IP 可省略"),
            };
        };
        if env.is_some() {
            return Err("凭据来源冲突");
        }
        let (kind, id) = value.as_str().and_then(|s| s.split_once(':')).ok_or(BAD)?;
        if id.len() != 32
            || !id
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(BAD);
        }
        let slot = format!("credential-{instance}-{id}");
        match kind {
            "file" => Ok(Self::File(slot)),
            "keyring" => Ok(Self::Keyring(slot)),
            "session" => Ok(Self::Session(slot)),
            _ => Err(BAD),
        }
    }
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Anonymous => "无认证",
            Self::Env(_) => "环境变量",
            Self::File(_) => "独立 0600 文件",
            Self::Keyring(_) => "系统密钥环",
            Self::Session(_) => "会话临时",
        }
    }
    pub(super) fn resolve(
        self,
        path: &Path,
        endpoint: &str,
        model: &str,
        lookup: impl FnOnce(&str) -> Option<String>,
        delivery: Option<Delivery>,
    ) -> Result<Option<String>, &'static str> {
        let auth = self.label();
        let mut value = match self {
            Self::Anonymous => return Ok(None),
            Self::Env(name) => {
                let mut v = lookup(&name).ok_or(ENV_ERROR)?;
                if !visible(v.as_bytes()) {
                    wipe(&mut v);
                    return Err(ENV_ERROR);
                }
                Value(v)
            }
            Self::File(slot) => storage::read_value(path, &slot)?,
            Self::Keyring(slot) => System.get(&slot)?.ok_or(BAD)?,
            Self::Session(slot) => {
                let Delivery(expected, target, pipe) = delivery.ok_or("当前会话没有该临时凭据")?;
                if expected != slot || target != endpoint {
                    return Err(BAD);
                }
                read_value(pipe)?
            }
        };
        if changed() {
            if endpoint.contains(&value.0) || model.contains(&value.0) {
                return Err(BAD);
            }
            let before = selection::View::current();
            super::onboard::authorize(&format!(
                "主模型凭据重新授权（{auth}），仅本次发送至 {}",
                target(endpoint)?
            ))?;
            if !before.fresh() {
                return Err(selection::RETRY);
            }
        }
        Ok(Some(std::mem::take(&mut value.0)))
    }
}

fn visible(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(u8::is_ascii_graphic)
}
pub(super) fn valid(bytes: &[u8]) -> bool {
    bytes.len() <= LIMIT && visible(bytes)
}
fn clear(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: 独占缓冲，防止销毁前的写入被优化掉。
        unsafe { std::ptr::write_volatile(b, 0) }
    }
}
pub(super) fn wipe(s: &mut str) {
    // SAFETY: 全部改为 NUL，仍为有效 UTF-8。
    clear(unsafe { s.as_bytes_mut() })
}
pub(crate) struct Value(pub(super) String);
impl Drop for Value {
    fn drop(&mut self) {
        wipe(&mut self.0)
    }
}

fn capture(
    fill: impl FnOnce(&mut [u8]) -> Result<usize, &'static str>,
) -> Result<Value, &'static str> {
    let mut bytes = vec![0; LIMIT + 1];
    let result = fill(&mut bytes).and_then(|n| {
        let data = bytes.get(..n).filter(|v| valid(v)).ok_or(BAD)?;
        Ok(Value(
            std::str::from_utf8(data).map_err(|_| BAD)?.to_owned(),
        ))
    });
    clear(&mut bytes);
    result
}
pub(super) fn read_value(mut input: impl Read) -> Result<Value, &'static str> {
    capture(|mut dst| {
        let mut n = 0;
        while !dst.is_empty() {
            let count = input.read(dst).map_err(|_| BAD)?;
            if count == 0 {
                break;
            }
            dst = &mut dst[count..];
            n += count;
        }
        Ok(n)
    })
}

// 独立匿名页，不让 fork 出来的普通命令看到父会话数据。
pub(super) struct Page(*mut u8, usize);
impl Page {
    pub(super) fn new(data: &[u8]) -> Result<Self, &'static str> {
        if !valid(data) {
            return Err(BAD);
        }
        // SAFETY: 只操作新映射的私有页。所有保护生效前不复制输入。
        unsafe {
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                LIMIT,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            if ptr == libc::MAP_FAILED {
                return Err(BAD);
            }
            let page = Self(ptr.cast(), data.len());
            if libc::madvise(ptr, LIMIT, libc::MADV_WIPEONFORK) != 0
                || libc::madvise(ptr, LIMIT, libc::MADV_DONTDUMP) != 0
                || libc::mlock(ptr, LIMIT) != 0
            {
                return Err(BAD);
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), page.0, data.len());
            Ok(page)
        }
    }
    pub(super) fn bytes(&self) -> &[u8] {
        // SAFETY: Page 独占映射，长度已由 insert 校验。
        unsafe { std::slice::from_raw_parts(self.0, self.1) }
    }
}
impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: 映射随 Page 释放，munmap 同时解锁。
        unsafe {
            clear(std::slice::from_raw_parts_mut(self.0, LIMIT));
            libc::munmap(self.0.cast(), LIMIT);
        }
    }
}

#[derive(Default)]
pub(crate) struct Vault(HashMap<String, (String, Page)>);
pub(crate) struct Delivery(String, String, io::PipeReader);
impl Vault {
    pub(super) fn adopt(&mut self, pending: Self) {
        self.0.extend(pending.0);
    }
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn insert(
        &mut self,
        slot: &str,
        endpoint: &str,
        data: &[u8],
    ) -> Result<(), &'static str> {
        if !valid(data) || self.0.contains_key(slot) {
            return Err(BAD);
        }
        self.0
            .insert(slot.into(), (endpoint.to_owned(), Page::new(data)?));
        Ok(())
    }
    pub(super) fn remove(&mut self, slot: &str) -> Result<(), &'static str> {
        self.0.remove(slot);
        if self.0.contains_key(slot) {
            Err(BAD)
        } else {
            Ok(())
        }
    }
    #[cfg(test)]
    pub(crate) fn prepare(&self) -> io::Result<Option<Delivery>> {
        self.prepare_for(&selection::View::current())
    }
    pub(crate) fn prepare_for(&self, view: &selection::View) -> io::Result<Option<Delivery>> {
        if self.0.is_empty() {
            return Ok(None);
        }
        let (cfg, Source::Session(slot)) =
            selection::local(Some(view)).map_err(io::Error::other)?
        else {
            return Ok(None);
        };
        self.deliver(slot, &cfg.permissions.raw_endpoint)
    }
    pub(super) fn deliver(&self, slot: String, endpoint: &str) -> io::Result<Option<Delivery>> {
        let (target, page) = self.0.get(&slot).ok_or_else(|| io::Error::other(BAD))?;
        if target != endpoint {
            return Err(io::Error::other("临时凭据与端点不匹配"));
        }
        // 写入量不超过 Linux PIPE_BUF，fork 前关闭写端。两端均 CLOEXEC。
        let (reader, mut writer) = io::pipe()?;
        writer.write_all(page.bytes())?;
        Ok(Some(Delivery(slot, target.clone(), reader)))
    }
}

pub(crate) trait Keyring {
    fn available(&self) -> bool;
    fn get(&self, slot: &str) -> Result<Option<Value>, &'static str>;
    fn put(&self, slot: &str, data: &[u8]) -> Result<(), &'static str>;
    fn remove(&self, slot: &str) -> Result<(), &'static str>;
}

// Linux 用户密钥环。只查已有项，不调用 request_key 或启动桌面解锁程序。
pub(crate) struct System;
const USER_RING: libc::c_long = -4;
impl System {
    fn find(&self, slot: &str) -> Result<Option<libc::c_long>, &'static str> {
        if !self.available() {
            return Err(CHOOSE);
        }
        let name = std::ffi::CString::new(format!("rush:{slot}")).map_err(|_| BAD)?;
        // SAFETY: KEYCTL_SEARCH 的两个 C 字符串在调用期间存活。
        let id = unsafe {
            libc::syscall(
                libc::SYS_keyctl,
                10,
                USER_RING,
                c"user".as_ptr(),
                name.as_ptr(),
                0,
            )
        };
        if id >= 0 {
            Ok(Some(id))
        } else if io::Error::last_os_error().raw_os_error() == Some(libc::ENOKEY) {
            Ok(None)
        } else {
            Err(CHOOSE)
        }
    }
}
impl Keyring for System {
    fn available(&self) -> bool {
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none()
            || (std::env::var_os("DISPLAY").is_none()
                && std::env::var_os("WAYLAND_DISPLAY").is_none())
        {
            return false;
        }
        // SAFETY: KEYCTL_GET_KEYRING_ID，不请求创建。
        unsafe { libc::syscall(libc::SYS_keyctl, 0, USER_RING, 0, 0, 0) >= 0 }
    }
    fn get(&self, slot: &str) -> Result<Option<Value>, &'static str> {
        let Some(id) = self.find(slot)? else {
            return Ok(None);
        };
        capture(|dst| {
            // SAFETY: KEYCTL_READ 的目标缓冲可写，内核可能返回大于容量的所需长度。
            let n =
                unsafe { libc::syscall(libc::SYS_keyctl, 11, id, dst.as_mut_ptr(), dst.len(), 0) };
            usize::try_from(n).map_err(|_| BAD)
        })
        .map(Some)
    }
    fn put(&self, slot: &str, data: &[u8]) -> Result<(), &'static str> {
        if self.find(slot)?.is_some() {
            return Err(BAD);
        }
        let name = std::ffi::CString::new(format!("rush:{slot}")).map_err(|_| BAD)?;
        // SAFETY: 类型、名称和载荷均在同步系统调用结束前保持有效。
        let id = unsafe {
            libc::syscall(
                libc::SYS_add_key,
                c"user".as_ptr(),
                name.as_ptr(),
                data.as_ptr(),
                data.len(),
                USER_RING,
            )
        };
        if id < 0 { Err(CHOOSE) } else { Ok(()) }
    }
    fn remove(&self, slot: &str) -> Result<(), &'static str> {
        if let Some(id) = self.find(slot)? {
            // SAFETY: KEYCTL_UNLINK 只接收两个内核标识符。
            if unsafe { libc::syscall(libc::SYS_keyctl, 9, id, USER_RING, 0, 0) } < 0 {
                return Err(BAD);
            }
        }
        if self.find(slot)?.is_some() {
            Err(BAD)
        } else {
            Ok(())
        }
    }
}
