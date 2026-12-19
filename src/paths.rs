use std::env;
use std::path::PathBuf;

pub(crate) fn location(key: &str, fallback: &str, name: &str) -> Option<PathBuf> {
    env::var_os(key)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|p| p.join(fallback))
        })
        .map(|p| p.join("rush").join(name))
}
