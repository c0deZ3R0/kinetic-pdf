//! Prepare the bundled Claude installer and reveal it in Windows Explorer.
//! Claude Desktop owns installation.
//! PATH: src/app/settings/extension.rs
//! CONSUMED BY: the local Assistant access Settings page.
use std::{fs, io::{self, Write}, path::{Path, PathBuf}};

fn installer_path(root: &Path) -> PathBuf {
    root.join("kinetic-pdf").join("extensions").join("Kinetic-PDF.mcpb")
}

fn extract(root: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let path = installer_path(root);
    let dir = path.parent().expect("installer has a containing folder");
    fs::create_dir_all(dir)?;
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
    let file = prepare()?;
    std::process::Command::new("explorer.exe").raw_arg(explorer_select_arg(&file)).spawn()?;
    Ok(())
}

fn explorer_select_arg(file: &Path) -> std::ffi::OsString {
    // Explorer's /select parser needs native separators even though filesystem APIs accept '/'.
    let mut arg = std::ffi::OsString::from("/select,\"");
    arg.push(file);
    arg.push("\"");
    arg
}

#[test]
fn explorer_selects_the_installer_using_a_native_path() {
    let file = installer_path(Path::new(r"C:\Users\Test User\AppData\Local"));
    assert_eq!(explorer_select_arg(&file), r#"/select,"C:\Users\Test User\AppData\Local\kinetic-pdf\extensions\Kinetic-PDF.mcpb""#);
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
