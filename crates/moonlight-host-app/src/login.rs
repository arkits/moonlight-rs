//! "Start at login" for the host app, per platform:
//! a LaunchAgent (macOS), the `HKCU\…\Run` key (Windows), an XDG autostart entry (Linux).

#[cfg(not(target_os = "windows"))]
use std::path::PathBuf;

#[cfg(target_os = "macos")]
const LABEL: &str = "com.moonlight-rs.host";

fn exe() -> Option<String> {
    std::env::current_exe().ok().map(|p| p.display().to_string())
}

#[cfg(target_os = "macos")]
fn agent_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.home_dir().join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

#[cfg(target_os = "macos")]
pub fn enabled() -> bool {
    agent_path().is_some_and(|p| p.exists())
}

#[cfg(target_os = "macos")]
pub fn set(on: bool) -> anyhow::Result<()> {
    let path = agent_path().ok_or_else(|| anyhow::anyhow!("no home directory"))?;
    if !on {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let exe = exe().ok_or_else(|| anyhow::anyhow!("cannot find our executable"))?;
    let xml_exe = exe.replace('&', "&amp;").replace('<', "&lt;");
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(
        &path,
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{xml_exe}</string><string>--hidden</string></array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#
        ),
    )?;
    Ok(())
}

#[cfg(target_os = "windows")]
const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

#[cfg(target_os = "windows")]
pub fn enabled() -> bool {
    std::process::Command::new("reg").args(["query", RUN_KEY, "/v", "MoonlightHost"]).output().is_ok_and(|o| o.status.success())
}

#[cfg(target_os = "windows")]
pub fn set(on: bool) -> anyhow::Result<()> {
    let status = if on {
        let exe = exe().ok_or_else(|| anyhow::anyhow!("cannot find our executable"))?;
        std::process::Command::new("reg").args(["add", RUN_KEY, "/v", "MoonlightHost", "/t", "REG_SZ", "/d", &format!("\"{exe}\" --hidden"), "/f"]).status()?
    } else {
        std::process::Command::new("reg").args(["delete", RUN_KEY, "/v", "MoonlightHost", "/f"]).status()?
    };
    if !status.success() && on {
        anyhow::bail!("reg.exe failed");
    }
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn desktop_path() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|d| d.config_dir().join("autostart/moonlight-host.desktop"))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn enabled() -> bool {
    desktop_path().is_some_and(|p| p.exists())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn set(on: bool) -> anyhow::Result<()> {
    let path = desktop_path().ok_or_else(|| anyhow::anyhow!("no config directory"))?;
    if !on {
        let _ = std::fs::remove_file(&path);
        return Ok(());
    }
    let exe = exe().ok_or_else(|| anyhow::anyhow!("cannot find our executable"))?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, format!("[Desktop Entry]\nType=Application\nName=Moonlight Host\nExec=\"{exe}\" --hidden\nX-GNOME-Autostart-enabled=true\n"))?;
    Ok(())
}
