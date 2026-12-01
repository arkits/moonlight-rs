//! On-disk box art cache (`<cache dir>/boxart/<host uuid>/<app id>.png`).

use std::path::PathBuf;

fn dir(host_uuid: &str) -> Option<PathBuf> {
    let base = directories::ProjectDirs::from("com", "moonlight-rs", "Moonlight")?
        .cache_dir()
        .join("boxart");
    // Host ids are UUID-like; refuse anything that could escape the cache directory.
    host_uuid
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
        .then(|| base.join(host_uuid))
}

pub fn load(host_uuid: &str, app_id: u32) -> Option<Vec<u8>> {
    std::fs::read(dir(host_uuid)?.join(format!("{app_id}.png"))).ok()
}

pub fn store(host_uuid: &str, app_id: u32, png: &[u8]) {
    let Some(dir) = dir(host_uuid) else { return };
    if std::fs::create_dir_all(&dir).is_ok() {
        let _ = std::fs::write(dir.join(format!("{app_id}.png")), png);
    }
}
