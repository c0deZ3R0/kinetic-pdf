//! Materialize the bundled Claude installer on request; Claude owns installation.
//! PATH: src/app/settings/extension.rs
//! CONSUMED BY: the local Assistant access Settings page.
use std::{fs, io::{self, Write}, path::{Path, PathBuf}};

fn extract(root: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let dir = root.join("kinetic-pdf").join("extensions");
    fs::create_dir_all(&dir)?;
    let path = dir.join("Kinetic-PDF.mcpb");
    if fs::metadata(&path).is_ok_and(|m| m.len() == bytes.len() as u64) && fs::read(&path)? == bytes { return Ok(path); }
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(bytes)?;
    temp.persist(&path)?;
    Ok(path)
}

fn app_data() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or_else(|| io::Error::other("Local AppData unavailable"))
}

pub(super) fn prepare() -> io::Result<PathBuf> {
    extract(&app_data()?, include_bytes!(env!("KINETIC_MCPB_PATH")))
}

pub(super) fn reveal() -> io::Result<()> {
    use std::os::windows::process::CommandExt;
    let file = app_data()?.join("kinetic-pdf/extensions/Kinetic-PDF.mcpb");
    if !file.is_file() { return Err(io::Error::other("Installer missing. Turn MCP off and enable it again to prepare the file.")); }
    // Explorer requires the comma and quoted absolute path in a single switch.
    std::process::Command::new("explorer.exe").raw_arg(format!("/select,\"{}\"", file.display())).spawn()?;
    Ok(())
}

#[test]
fn installer_is_reused_or_replaced_in_user_folder() {
    let root = tempfile::tempdir().unwrap();
    let p = extract(root.path(), b"first").unwrap();
    assert_eq!(p, root.path().join("kinetic-pdf/extensions/Kinetic-PDF.mcpb"));
    assert_eq!(extract(root.path(), b"first").unwrap(), p);
    extract(root.path(), b"other").unwrap();
    assert_eq!(fs::read(p).unwrap(), b"other");
}
