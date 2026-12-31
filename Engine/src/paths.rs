use std::path::{Path, PathBuf};
#[derive(Clone)]
pub struct Paths {
    #[cfg(test)]
    pub root: PathBuf,
    pub data: PathBuf,
    pub engine: PathBuf,
}
impl Paths {
    pub fn new(root: PathBuf) -> Self {
        Paths {
            engine: root.join("engine"),
            data: root.join("data"),
            #[cfg(test)]
            root,
        }
    }

    pub fn ensure(&self) {
        // The engine can still start if its optional artwork cache is unavailable.
        let _ = std::fs::create_dir_all(self.data.join("cache"));
    }
}

pub fn write_replacing_private(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temp = path.with_file_name(format!(
        "{name}.{}.{}.tmp",
        std::process::id(),
        rand::random::<u128>()
    ));
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(&temp)?;
    let write = (|| -> std::io::Result<()> {
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    drop(file);
    let result = write.and_then(|_| std::fs::rename(&temp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}
