//! Settings → Permissions → Folders on this Mac: the folders ZLO was given
//! one at a time through macOS's open panel, instead of a whole Desktop,
//! Documents or Downloads switch (`folder_access.rs`).
//!
//! A change reaches a running backend only when it restarts, and a restart
//! stops the threads running now, so it is the person's to press (as for a
//! CLI install, `cli_install::restart_now`); otherwise it applies at the
//! next start.

use std::path::PathBuf;

use rune::{El, FileDialogOptions, Tx};
use rune_kit::Kit;

use crate::folder_access;
use crate::pages::common::{Btn, button_xs, group_header, rows_card, setting_row};
use crate::state::State;

/// System Settings → Privacy & Security → Full Disk Access.
const FULL_DISK_ACCESS: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles";

pub fn view(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let mut rows: Vec<El> = folder_access::list()
        .into_iter()
        .enumerate()
        .map(|(ix, (path, opens))| {
            let shown = shown(&path);
            let forget = button_xs("Forget", Btn::Outline)
                .on_press(move |s: &mut State| forget(s, path.clone()))
                .build(k)
                .key(format!("folder-forget-{ix}"));
            let note = (!opens)
                .then_some("Not available now (a drive not plugged in?). Tried again next start.");
            setting_row(p, &shown, note, forget)
        })
        .collect();
    let add = button_xs("Add folder…", Btn::Primary)
        .on_press(|_: &mut State, tx: &mut Tx| pick(tx))
        .build(k)
        .key("folder-add");
    if folder_access::pending() {
        rows.push(restart_row(s, k));
    }
    rows.push(setting_row(
        p,
        "Add a folder",
        Some(
            "Pick one folder in Desktop, Documents, Downloads, iCloud Drive or a drive. \
             ZLO and its agents can use only that folder, so you can turn down macOS's \
             whole-folder prompt.",
        ),
        add,
    ));
    // The other choice: everything. Only macOS can switch that on, so this
    // opens its Full Disk Access list, where ZLO is one switch.
    if cfg!(target_os = "macos") {
        let all = button_xs("Allow all my files…", Btn::Outline)
            .on_press(|s: &mut State| {
                if let Err(e) = crate::system::open(FULL_DISK_ACCESS) {
                    s.pages.settings.error = Some(format!("Could not open System Settings: {e}"));
                }
            })
            .build(k)
            .key("folder-allow-all");
        rows.push(setting_row(
            p,
            "Or allow everything",
            Some(
                "Opens System Settings → Full Disk Access: turn on ZLO there and it and its \
                 agents can use all your files, no folder by folder.",
            ),
            all,
        ));
    }
    rune::col()
        .w_full()
        .child(group_header(
            p,
            zlo_client::mac_or!("Folders on this Mac", "Folders on this computer"),
            Some("What ZLO may read and change in folders macOS protects."),
        ))
        .child(rows_card(p, rows))
}

/// The running backend started before the last change: Restart IronClaw,
/// or leave it for the next start.
fn restart_row(s: &State, k: &Kit) -> El {
    let restarting = crate::cli_install::restarting(s);
    let mut restart = button_xs(
        if restarting {
            "Restarting…"
        } else {
            "Restart ZLO's backend"
        },
        Btn::Outline,
    )
    .disabled(restarting || !crate::cli_install::backend_on_this_mac(s));
    if !restarting {
        restart = restart.on_press(restart_now);
    }
    setting_row(
        &s.palette,
        "Restart to apply",
        Some(
            "ZLO's backend started before this change, so its agents do not have it yet. \
             Restart it now (threads running now stop), or it applies the next time ZLO starts.",
        ),
        restart.build(k).key("folder-restart"),
    )
}

fn restart_now(s: &mut State) {
    if crate::cli_install::restarting(s) || !crate::cli_install::backend_on_this_mac(s) {
        return;
    }
    if crate::service::restart() {
        crate::cli_install::note_restart(s);
        s.pages.settings.notice =
            Some("ZLO's backend is restarting with the new folder list.".into());
    } else {
        s.pages.settings.error =
            Some("This app did not start the backend, so restart it yourself to apply.".into());
    }
}

fn pick(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Give ZLO this folder".into(),
        ..Default::default()
    };
    tx.open_folder(options, |s: &mut State, result, _| match result {
        Ok(Some(folder)) => match folder_access::add(&folder) {
            Ok(true) => s.pages.settings.notice = Some("Folder added.".into()),
            Ok(false) => {
                s.pages.settings.notice = Some("A folder you added already holds that one.".into())
            }
            Err(e) => s.pages.settings.error = Some(e),
        },
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %e, "folder picker failed"),
    });
}

/// ZLO drops its bookmark. macOS may still let it in (a whole-folder switch,
/// or consent it keeps), so the note says what changed, not "revoked".
fn forget(s: &mut State, path: PathBuf) {
    match folder_access::forget(&path) {
        Ok(true) => {
            s.pages.settings.notice = Some(format!(
                "ZLO forgot {}. To block it entirely, check Files and Folders in System Settings.",
                shown(&path)
            ))
        }
        Ok(false) => {}
        Err(e) => s.pages.settings.error = Some(e),
    }
}

/// `~/Documents/site` rather than the full home path.
fn shown(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|h| path.strip_prefix(h).ok().map(|r| r.to_path_buf())) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}
