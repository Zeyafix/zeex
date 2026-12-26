#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod connection;
#[cfg(any(windows, test))]
mod file_open_store;
#[cfg(any(windows, test))]
mod qr;
#[cfg(any(windows, test))]
mod updater;
#[cfg(windows)]
#[allow(unsafe_code)]
mod win32;
#[cfg(any(windows, test))]
mod workspace_store;

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    win32::run()
}

#[cfg(not(windows))]
fn main() {
    eprintln!("ZeEx.exe requires Windows.");
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_enrichment;
