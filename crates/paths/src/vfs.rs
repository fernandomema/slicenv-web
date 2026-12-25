//! In-memory file system for the browser build (wasm32 has no OS files). Files the user
//! picks are copied here and the rest of the app keeps working with `Path`s.
//! shortcut: one global map, single thread; no persistence (OPFS/IndexedDB is the next step).
use std::{
    cell::RefCell,
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
};

thread_local! {
    static FILES: RefCell<BTreeMap<PathBuf, Vec<u8>>> = const { RefCell::new(BTreeMap::new()) };
}

fn not_found(path: &Path) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, format!("{}: no such file (in-memory)", path.display()))
}

pub fn put(path: impl AsRef<Path>, bytes: Vec<u8>) {
    FILES.with(|f| f.borrow_mut().insert(path.as_ref().to_path_buf(), bytes));
}

pub fn get(path: impl AsRef<Path>) -> Option<Vec<u8>> {
    FILES.with(|f| f.borrow().get(path.as_ref()).cloned())
}

pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    get(path.as_ref()).ok_or_else(|| not_found(path.as_ref()))
}

pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    String::from_utf8(read(path)?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn write(path: impl AsRef<Path>, contents: impl AsRef<[u8]>) -> io::Result<()> {
    put(path, contents.as_ref().to_vec());
    Ok(())
}

pub fn remove_file(path: impl AsRef<Path>) -> io::Result<()> {
    FILES.with(|f| f.borrow_mut().remove(path.as_ref()).map(|_| ()).ok_or_else(|| not_found(path.as_ref())))
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    let bytes = read(from.as_ref())?;
    put(to, bytes);
    remove_file(from)
}

pub fn exists(path: impl AsRef<Path>) -> bool {
    FILES.with(|f| f.borrow().contains_key(path.as_ref()))
}

pub fn len(path: impl AsRef<Path>) -> Option<u64> {
    FILES.with(|f| f.borrow().get(path.as_ref()).map(|b| b.len() as u64))
}

/// Direct children (files only) of `dir`.
pub fn list(dir: impl AsRef<Path>) -> Vec<PathBuf> {
    FILES.with(|f| f.borrow().keys().filter(|p| p.parent() == Some(dir.as_ref())).cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        write("/a/b.txt", "hi").unwrap();
        assert_eq!(read_to_string("/a/b.txt").unwrap(), "hi");
        rename("/a/b.txt", "/a/c.txt").unwrap();
        assert!(!exists("/a/b.txt") && exists("/a/c.txt"));
        assert_eq!(list("/a"), vec![PathBuf::from("/a/c.txt")]);
        assert!(read("/nope").is_err());
    }
}
