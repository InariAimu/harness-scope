use serde::Serialize;
use std::time::Duration;
use tauri::utils::{config::BundleType, platform::bundle_type};
use tauri::{async_runtime::Mutex, ipc::Channel, AppHandle, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

#[derive(Default)]
pub struct Updates(Mutex<Option<Update>>);

pub fn setup(app: &AppHandle) -> tauri::Result<()> {
    app.manage(Updates::default());
    if updater_configured(app) {
        app.plugin(tauri_plugin_updater::Builder::new().build())?;
    }
    Ok(())
}

#[tauri::command]
pub fn desktop_updates_enabled(app: AppHandle) -> bool {
    updater_configured(&app)
}

fn updater_configured(app: &AppHandle) -> bool {
    matches!(bundle_type(), Some(BundleType::Nsis))
        && app.config().plugins.0.contains_key("updater")
}

#[tauri::command]
pub async fn desktop_check_update(
    app: AppHandle,
    updates: State<'_, Updates>,
) -> Result<Option<String>, String> {
    let mut pending = updates
        .0
        .try_lock()
        .map_err(|_| "An update operation is already in progress.")?;
    *pending = None;
    if !updater_configured(&app) {
        return Err("This build has no update channel.".into());
    }
    let update = app
        .updater_builder()
        .configure_client(|client| client.https_only(true))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|error| error.to_string())?
        .check()
        .await
        .map_err(|error| error.to_string())?;
    if update
        .as_ref()
        .is_some_and(|update| update.download_url.scheme() != "https")
    {
        return Err("The update installer URL must use HTTPS.".into());
    }
    let version = update.as_ref().map(|update| update.version.clone());
    *pending = update;
    Ok(version)
}

#[derive(Serialize)]
#[serde(tag = "phase", rename_all = "camelCase")]
pub enum InstallProgress {
    Downloading { percent: u64 },
    Verifying,
}

#[tauri::command]
pub async fn desktop_install_update(
    updates: State<'_, Updates>,
    version: String,
    progress: Channel<InstallProgress>,
) -> Result<(), String> {
    let pending = updates
        .0
        .try_lock()
        .map_err(|_| "An update operation is already in progress.")?;
    let mut update = pending
        .as_ref()
        .filter(|update| update.version == version)
        .cloned()
        .ok_or("Check for updates again before installing.")?;
    update.timeout = Some(Duration::from_secs(600));

    let mut received = 0u64;
    let mut last_percent = None;
    update
        .download_and_install(
            |chunk_size, total| {
                received += chunk_size as u64;
                if let Some(total) = total.filter(|&total| total > 0) {
                    let percent = (received.saturating_mul(100) / total).min(100);
                    if last_percent != Some(percent) {
                        last_percent = Some(percent);
                        let _ = progress.send(InstallProgress::Downloading { percent });
                    }
                }
            },
            || {
                let _ = progress.send(InstallProgress::Verifying);
            },
        )
        .await
        .map_err(|error| error.to_string())
}
