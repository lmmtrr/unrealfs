use crate::reader::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

pub type FileData = Vec<(PathBuf, Vec<u8>)>;

pub trait VirtualFiles: Send + Sync {
    fn read(&self, key: &str, path: &Path) -> Option<Result<FileData>>;
    fn read_header(&self, key: &str) -> Result<Vec<u8>> {
        Err(format!("{} has no package header", key))
    }
}

struct Mount {
    prefix: String,
    files: Box<dyn VirtualFiles>,
    written: Mutex<HashMap<String, Arc<OnceLock<Result<()>>>>>,
}

static MOUNTS: RwLock<Vec<Arc<Mount>>> = RwLock::new(Vec::new());

pub fn normalize(path: &str) -> String {
    let text = path.replace('\\', "/");
    if cfg!(windows) { text.to_lowercase() } else { text }
}

fn prefix_of(dir: &Path) -> String {
    format!("{}/", normalize(&dir.to_string_lossy()).trim_end_matches('/'))
}

fn write_all(files: FileData) -> Result<()> {
    for (path, bytes) in files {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {}", parent.display(), e))?;
        }
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {}", path.display(), e))?;
    }
    Ok(())
}

fn find(path: &Path) -> Option<(Arc<Mount>, String)> {
    let mounts = MOUNTS.read().unwrap();
    if mounts.is_empty() {
        return None;
    }
    let text = normalize(&path.to_string_lossy());
    mounts.iter().find_map(|m| Some((m.clone(), text.strip_prefix(&m.prefix)?.to_string())))
}

pub fn mount(dir: &Path, files: Box<dyn VirtualFiles>) {
    forget(dir);
    MOUNTS.write().unwrap().push(Arc::new(Mount { prefix: prefix_of(dir), files, written: Mutex::default() }));
}

pub fn read(path: &Path) -> Option<Result<FileData>> {
    let (mount, key) = find(path)?;
    mount.files.read(&key, path)
}

pub fn read_header(path: &Path) -> Result<Vec<u8>> {
    let (mount, key) = find(path).ok_or_else(|| format!("{} is not mounted", path.display()))?;
    mount.files.read_header(&key)
}

pub fn ensure(path: &Path) -> Result<()> {
    let Some((mount, key)) = find(path) else { return Ok(()) };
    let written = mount.written.lock().unwrap().entry(key.clone()).or_default().clone();
    written.get_or_init(|| mount.files.read(&key, path).map_or(Ok(()), |files| files.and_then(write_all))).clone()
}

pub fn forget(dir: &Path) {
    let prefix = prefix_of(dir);
    MOUNTS.write().unwrap().retain(|m| m.prefix != prefix);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counted(Arc<AtomicUsize>);

    impl VirtualFiles for Counted {
        fn read(&self, key: &str, path: &Path) -> Option<Result<FileData>> {
            if key.eq_ignore_ascii_case("game/a.uasset") {
                self.0.fetch_add(1, Ordering::SeqCst);
                return Some(Ok(vec![(path.with_extension("uexp"), vec![1, 2, 3])]));
            }
            None
        }
    }

    #[test]
    fn reads_without_writing_and_writes_once_on_demand() {
        let dir = std::env::temp_dir().join(format!("unrealfs_lazy_{}", std::process::id()));
        let uasset = dir.join("game").join("a.uasset");
        let uexp = uasset.with_extension("uexp");
        let calls = Arc::new(AtomicUsize::new(0));
        mount(&dir, Box::new(Counted(calls.clone())));
        assert_eq!(read(&uasset).unwrap().unwrap(), [(uexp.clone(), vec![1, 2, 3])]);
        assert!(!uexp.exists());
        ensure(&uasset).unwrap();
        ensure(&uasset).unwrap();
        ensure(&dir.join("game").join("missing.png")).unwrap();
        assert_eq!(std::fs::read(&uexp).unwrap(), [1, 2, 3]);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        forget(&dir);
        assert!(read(&uasset).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
