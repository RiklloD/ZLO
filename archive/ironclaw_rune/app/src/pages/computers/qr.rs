//! Crisp, scannable QR code rasterization, the **Pair a phone or computer**
//! disclosure (`pair_card`: one row with "Show QR / code", unfolding to the
//! QR plate, scope switcher, copyable link/code and the Tailscale fallback),
//! and the active computer's **Paired devices** card (`devices_card`).
//!
//! Encodes the canonical pairing link (`https://<tailnet>/pair#code=<CODE>`)
//! with Error Correction Level M and a 4-module quiet zone on a pure white
//! plate (`#FFFFFF`) with deep charcoal modules (`#111111`), integer-upscaled
//! so every module edge stays razor-sharp on HiDPI displays and scans reliably
//! in both light and dark themes.

use qrcode::{Color as QrColor, EcLevel, QrCode};
use rune::{Color, El, Pixels, SurfaceFit, TextStyle, col, el, row, text};
use rune_kit::Kit;
use zlo_client::environment_access::{DevicePairedBy, DeviceSummary};

use crate::design::{Palette, motion};
use crate::pages::common::controls::{muted, press_button, styled};
use crate::pages::common::ts::{MONO_XS, sm_medium, xs};
use crate::pages::common::{
    Btn, SM, Tone, XS, block_fill, button, glyph, label, para, pressable, rows_card, segmented, tag,
};
use crate::pages::flash;
use crate::remote::pairing::{self, Issued, PairingScope};
use crate::state::State;

use super::{mesh, roles};

/// Standard QR quiet zone in modules (ISO/IEC 18004 specifies >= 4).
const QUIET_MODULES: usize = 4;
/// Pixels per QR module in the backing RGBA buffer (crisp at 2x Retina).
const MODULE_PX: usize = 8;
/// Visual side of the QR plate in logical points (integer-friendly, unscaled).
const QR_PLATE_PT: f32 = 156.;

/// Dark module RGBA (`#111111`, opaque).
const DARK: [u8; 4] = [0x11, 0x11, 0x11, 0xFF];
/// Light module / quiet zone RGBA (`#FFFFFF`, opaque).
const LIGHT: [u8; 4] = [0xFF, 0xFF, 0xFF, 0xFF];

/// Render `payload` into a `rune::Pixels` image ready for `.pixels_fit(..)`.
/// Returns `None` if `payload` is empty or cannot be encoded.
pub fn render_pixels(payload: &str) -> Option<Pixels> {
    let (side, rgba) = render_rgba(payload)?;
    let pixels = Pixels::new();
    pixels.set(side, side, rgba);
    Some(pixels)
}

/// Pure RGBA8 rasterizer (kept separate so unit tests can inspect exact pixels
/// without a Rune window).
pub(crate) fn render_rgba(payload: &str) -> Option<(u32, Vec<u8>)> {
    if payload.trim().is_empty() {
        return None;
    }
    let code = QrCode::with_error_correction_level(payload.as_bytes(), EcLevel::M).ok()?;
    let width = code.width();
    let total_modules = width + QUIET_MODULES * 2;
    let side = total_modules * MODULE_PX;
    let mut rgba = vec![0xFFu8; side * side * 4];

    for my in 0..width {
        for mx in 0..width {
            let color = match code[(mx, my)] {
                QrColor::Dark => DARK,
                QrColor::Light => LIGHT,
            };
            let px0 = (mx + QUIET_MODULES) * MODULE_PX;
            let py0 = (my + QUIET_MODULES) * MODULE_PX;
            for dy in 0..MODULE_PX {
                let row_start = ((py0 + dy) * side + px0) * 4;
                for dx in 0..MODULE_PX {
                    let off = row_start + dx * 4;
                    rgba[off..off + 4].copy_from_slice(&color);
                }
            }
        }
    }
    Some((side as u32, rgba))
}

/// What the pairing disclosure's button says.
pub(crate) fn pair_toggle_label(open: bool) -> &'static str {
    if open { "Hide" } else { "Show QR / code" }
}

/// **Pair a phone or computer**: one row, with the QR and code folded
/// under it (`pairing::pair_panel_open`: open by itself only while
/// nothing is paired).
pub(super) fn pair_card(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let open = pairing::pair_panel_open(s);
    let head = row()
        .key("pair-disclosure")
        .w_full()
        .min_h(56.)
        .px(16.)
        .py(10.)
        .gap(12.)
        .center_y()
        .child(
            row()
                .w(28.)
                .h(28.)
                .center()
                .radius(8.)
                .fill(block_fill(p))
                .child(glyph(&crate::icons::QR_CODE, 14., p.text_muted)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(label("Pair a phone or computer", SM, 500., p.text))
                .child(para(
                    "Scan with the ZLO phone app, or open the link on the other device. Each code works once.",
                    XS,
                    p.text_muted,
                )),
        )
        .child(press_button(
            k,
            "pair-toggle",
            pair_toggle_label(open),
            Btn::Secondary,
            Some(if open {
                &crate::icons::CHEVRON_UP
            } else {
                &crate::icons::QR_CODE
            }),
            false,
            pairing::toggle_pair_panel,
        ));
    let mut rows = vec![head];
    if open {
        rows.push(pair_block(s, k));
    }
    rows_card(p, rows).key("pair-card")
}

/// **Paired devices on <computer>**, in its own card.
pub(super) fn devices_card(s: &State, k: &Kit) -> El {
    rows_card(&s.palette, [devices_block(s, k)]).key("paired-devices-card")
}

fn pair_block(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let tailnet_ready = pairing::tailnet_link_origin(s).is_some();

    let mut out = col()
        .key("pair-qr-block")
        .transition(motion::reveal())
        .w_full()
        .padding(16.)
        .gap(12.);
    if tailnet_ready {
        out = out.child(ready_qr_row(s, k));
    } else {
        out = out.child(fallback_qr_row(s, k));
        if let Some(issued) = &page.issued {
            out = out.child(code_only_strip(s, k, issued));
        }
    }
    if let Some(e) = &page.issue_error {
        out = out.child(styled(e.clone(), xs(), p.danger).wrap());
    }
    out
}

fn ready_qr_row(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let active_label = s.onboarding.computer.label();
    let heading = if crate::remote::backend_is_remote(s) {
        format!("Scan to pair with {active_label}")
    } else {
        "Scan to pair".into()
    };

    let selected_ix = match page.pair_scope {
        PairingScope::Full => 0,
        PairingScope::ReadOnly => 1,
    };
    let scope_picker = segmented(
        k,
        &["Full control", "Read-only"],
        selected_ix,
        page.issuing,
        |s: &mut State, ix, _| {
            let scope = if ix == 1 {
                PairingScope::ReadOnly
            } else {
                PairingScope::Full
            };
            pairing::set_pair_scope(s, scope);
        },
    );

    let (plate, right_details) = match &page.issued {
        Some(issued) => {
            let expired = issued.expires_at <= chrono::Utc::now();
            let plate = qr_plate(p, issued, expired, page.issuing);
            let copied = flash::shows(s, "copy-link");
            let link = issued.link.clone();
            let code = issued.code.clone();
            let expiry_text = if expired {
                "Expired".to_string()
            } else {
                format!("Expires {}", crate::jobs::when(issued.expires_at))
            };
            let details = col()
                .grow(1.)
                .min_w(0.)
                .gap(10.)
                .child(label(heading, SM, 500., p.text))
                .child(scope_picker)
                .child(
                    row()
                        .gap(10.)
                        .center_y()
                        .child(
                            text(issued.code.clone())
                                .font(TextStyle::new(20., 600.).mono())
                                .color(if expired { p.text_faint } else { p.text })
                                .selectable(true),
                        )
                        .child(styled(expiry_text, xs(), p.text_muted)),
                )
                .children((!link.is_empty()).then(|| {
                    styled(link.clone(), MONO_XS, p.text_faint)
                        .selectable(true)
                        .truncate()
                        .min_w(0.)
                }))
                .child(
                    row()
                        .gap(6.)
                        .center_y()
                        .child(
                            pressable(
                                button(if copied { "Copied" } else { "Copy link" }, Btn::Secondary)
                                    .icon(if copied {
                                        &crate::icons::CHECK
                                    } else {
                                        &crate::icons::COPY
                                    })
                                    .rolling("copy-link-label")
                                    .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                                        tx.copy(if link.is_empty() {
                                            code.clone()
                                        } else {
                                            link.clone()
                                        });
                                        flash::flash(s, "copy-link", tx);
                                    })
                                    .build(k),
                            )
                            .key("copy-link"),
                        )
                        .child(press_button(
                            k,
                            "new-code",
                            "New code",
                            Btn::Ghost,
                            Some(&crate::icons::REFRESH_CW),
                            page.issuing,
                            pairing::issue_code,
                        )),
                );
            (plate, details)
        }
        None => {
            let plate = placeholder_plate(p);
            let details = col()
                .grow(1.)
                .min_w(0.)
                .gap(10.)
                .child(label(heading, SM, 500., p.text))
                .child(scope_picker)
                .child(muted(
                    p,
                    if page.issuing {
                        "Generating pairing QR code…"
                    } else {
                        "Generate a one-time QR code and link for your phone or another computer."
                    },
                ))
                .child(row().gap(6.).child(press_button(
                    k,
                    "issue-code",
                    "Generate QR code",
                    Btn::Secondary,
                    Some(&crate::icons::REFRESH_CW),
                    page.issuing,
                    pairing::issue_code,
                )));
            (plate, details)
        }
    };

    row()
        .key("qr-ready-row")
        .transition(motion::reveal())
        .w_full()
        .gap(20.)
        .center_y()
        .child(plate)
        .child(right_details)
}

fn qr_plate(p: &Palette, issued: &Issued, expired: bool, issuing: bool) -> El {
    let rim = if p.light {
        Color::BLACK.alpha(0.07)
    } else {
        Color::TRANSPARENT
    };
    let mut plate = el()
        .key("qr-plate")
        .w(QR_PLATE_PT)
        .h(QR_PLATE_PT)
        .radius(12.)
        .continuous_corners()
        .clip_rounded(12.)
        .fill(Color::WHITE)
        .border(1., rim);
    if let Some(pixels) = &issued.qr {
        let opacity = if expired {
            0.14
        } else if issuing {
            0.35
        } else {
            1.0
        };
        plate = plate.child(
            el().w(QR_PLATE_PT)
                .h(QR_PLATE_PT)
                .opacity(opacity)
                .pixels_fit(pixels, SurfaceFit::Fit)
                .a11y_hidden(),
        );
    } else {
        plate = plate
            .center()
            .child(glyph(&crate::icons::QR_CODE, 40., Color::BLACK.alpha(0.35)));
    }
    if expired {
        plate = plate.child(
            row()
                .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                .center()
                .child(label("Expired", XS, 600., Color::BLACK.alpha(0.65))),
        );
    }
    plate
}

fn placeholder_plate(p: &Palette) -> El {
    row()
        .key("qr-placeholder-plate")
        .w(QR_PLATE_PT)
        .h(QR_PLATE_PT)
        .center()
        .radius(12.)
        .continuous_corners()
        .fill(block_fill(p))
        .child(glyph(&crate::icons::QR_CODE, 40., p.text_faint))
}

fn fallback_qr_row(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let active_label = s.onboarding.computer.label();
    let step = mesh::next_step(s);
    let action = mesh::step_button(s, k, &step, Btn::Secondary, "qr-fallback");
    let issuing = s.remote.page.issuing;

    row()
        .key("qr-fallback-row")
        .w_full()
        .gap(20.)
        .center_y()
        .child(placeholder_plate(p))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(8.)
                .child(label(
                    "Turn on Tailscale access to pair your phone",
                    SM,
                    500.,
                    p.text,
                ))
                .child(para(
                    format!(
                        "Your phone reaches {active_label} over Tailscale. Nothing is exposed to the internet."
                    ),
                    XS,
                    p.text_muted,
                ))
                .children(action.map(|btn| row().pt(2.).child(btn)))
                .child(
                    row()
                        .pt(4.)
                        .gap(8.)
                        .center_y()
                        .child(
                            styled(
                                "No Tailscale? Make a code for a computer over SSH.",
                                xs(),
                                p.text_faint,
                            )
                            .grow(1.)
                            .min_w(0.),
                        )
                        .child(press_button(
                            k,
                            "issue-code-fallback",
                            "Make a code",
                            Btn::Quiet,
                            None,
                            issuing,
                            pairing::issue_code,
                        )),
                ),
        )
}

fn code_only_strip(s: &State, k: &Kit, issued: &Issued) -> El {
    let p = &s.palette;
    let expired = issued.expires_at <= chrono::Utc::now();
    let copied = flash::shows(s, "copy-link");
    let code = issued.code.clone();
    row()
        .key("issued-code-only")
        .transition(motion::reveal())
        .w_full()
        .pt(8.)
        .gap(12.)
        .center_y()
        .child(
            text(issued.code.clone())
                .font(TextStyle::new(18., 600.).mono())
                .color(if expired { p.text_faint } else { p.text })
                .selectable(true),
        )
        .child(
            styled(
                if expired {
                    "Expired".into()
                } else {
                    format!("Expires {}", crate::jobs::when(issued.expires_at))
                },
                xs(),
                p.text_muted,
            )
            .grow(1.),
        )
        .child(
            pressable(
                button(if copied { "Copied" } else { "Copy code" }, Btn::Secondary)
                    .icon(if copied {
                        &crate::icons::CHECK
                    } else {
                        &crate::icons::COPY
                    })
                    .rolling("copy-code-label")
                    .on_press(move |s: &mut State, tx: &mut rune::Tx| {
                        tx.copy(code.clone());
                        flash::flash(s, "copy-link", tx);
                    })
                    .build(k),
            )
            .key("copy-code-fallback"),
        )
}

/// The computer whose paired devices the list shows, mid-sentence: the
/// focused one ("this Mac" / "this computer" here, its name elsewhere).
fn devices_target(s: &State) -> String {
    if crate::remote::backend_is_remote(s) {
        s.onboarding.computer.label()
    } else {
        zlo_client::os_words::THIS_COMPUTER.to_string()
    }
}

/// First press on "Revoke agent" / "Revoke app": arms the confirmation,
/// revokes nothing.
pub(crate) fn arm_revoke(s: &mut State, device_id: &str) {
    s.remote.page.confirm_revoke = Some(device_id.to_string());
}

pub(crate) fn cancel_revoke(s: &mut State) {
    s.remote.page.confirm_revoke = None;
}

/// "Confirm revoke": revokes only the device that was armed.
pub(crate) fn confirm_revoke(s: &mut State, device_id: &str) {
    if s.remote.page.confirm_revoke.as_deref() == Some(device_id) {
        pairing::revoke(s, device_id.to_string());
    }
}

fn devices_block(s: &State, k: &Kit) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let target = devices_target(s);
    let mut col_el = col().key("paired-devices-block").w_full();

    match &page.devices {
        None => {
            col_el = col_el.child(
                muted(
                    p,
                    if page.devices_loading {
                        "Loading paired devices…"
                    } else {
                        "Not loaded."
                    },
                )
                .padding(16.),
            );
        }
        Some(Err(e)) => {
            col_el = col_el.child(styled(e.clone(), xs(), p.danger).wrap().padding(16.));
        }
        Some(Ok(list)) => {
            let active: Vec<&DeviceSummary> =
                list.iter().filter(|d| d.revoked_at.is_none()).collect();
            let revoked: Vec<&DeviceSummary> =
                list.iter().filter(|d| d.revoked_at.is_some()).collect();

            let mut hdr = row()
                .w_full()
                .px(16.)
                .pt(12.)
                .gap(6.)
                .center_y()
                .child(label(
                    roles::devices_heading(&target),
                    XS,
                    600.,
                    p.text_muted,
                ))
                .child(label(format!("{}", active.len()), XS, 500., p.text_faint))
                .child(el().grow(1.));
            if !revoked.is_empty() {
                let show = page.show_revoked;
                let count = revoked.len();
                hdr = hdr.child(press_button(
                    k,
                    "toggle-revoked",
                    &if show {
                        format!("Hide revoked ({count})")
                    } else {
                        format!("Show revoked ({count})")
                    },
                    Btn::Quiet,
                    None,
                    false,
                    |s| s.remote.page.show_revoked = !s.remote.page.show_revoked,
                ));
            }
            col_el = col_el.child(hdr).child(
                styled(roles::devices_explainer(&target), xs(), p.text_faint)
                    .px(16.)
                    .pb(2.),
            );

            if active.is_empty() && (!page.show_revoked || revoked.is_empty()) {
                col_el = col_el.child(
                    muted(
                        p,
                        "No devices paired yet. Scan the QR code above to pair your phone.",
                    )
                    .px(16.)
                    .pb(14.)
                    .pt(4.),
                );
            } else {
                for d in active {
                    col_el = col_el.child(device_row(s, k, d, &target));
                }
                col_el = col_el.child(el().h(4.));
                if page.show_revoked && !revoked.is_empty() {
                    col_el = col_el.child(
                        row()
                            .key("revoked-devices-label")
                            .w_full()
                            .px(16.)
                            .pt(10.)
                            .pb(2.)
                            .child(label(
                                "Revoked — no longer allowed in",
                                XS,
                                500.,
                                p.text_faint,
                            )),
                    );
                    for d in revoked {
                        col_el = col_el.child(device_row(s, k, d, &target).opacity(0.55));
                    }
                }
            }
        }
    }
    col_el
}

fn device_row(s: &State, k: &Kit, d: &DeviceSummary, target: &str) -> El {
    let p = &s.palette;
    let page = &s.remote.page;
    let os_glyph = mesh::os_icon(&d.os, false);
    let role = roles::DeviceRole::of(d);

    // Two lines: what it is, then what it is allowed. How it got in and
    // when it was last seen sit quietly at the far edge.
    let mut seen = match d.paired_by {
        DevicePairedBy::OneTimeCode => "Code".to_string(),
        DevicePairedBy::TailnetIdentity => "Tailnet login".to_string(),
    };
    if let Some(at) = d.last_seen_at {
        seen.push_str(&format!(" · seen {}", crate::jobs::ago(at)));
    }

    let revoked = d.revoked_at.is_some();
    let id = d.device_id.clone();
    let confirming = !revoked && page.confirm_revoke.as_deref() == Some(id.as_str());
    let revoking = page.revoking.as_deref() == Some(id.as_str());

    // While armed, "Cancel" takes the first button's place, so a double
    // click lands on Cancel, never on the revoke itself.
    let actions = if revoked {
        row().child(tag(p, "Revoked", Tone::Secondary))
    } else if confirming {
        row().child(press_button(
            k,
            &format!("revoke-no-{id}"),
            "Cancel",
            Btn::Ghost,
            None,
            false,
            cancel_revoke,
        ))
    } else {
        let id_ask = id.clone();
        row().child(press_button(
            k,
            &format!("revoke-{id}"),
            role.revoke_label(),
            Btn::Ghost,
            None,
            revoking,
            move |s| arm_revoke(s, &id_ask),
        ))
    };

    let main = row()
        .w_full()
        .min_h(44.)
        .px(16.)
        .py(6.)
        .gap(12.)
        .center_y()
        .child(
            row()
                .w(28.)
                .h(28.)
                .center()
                .radius(8.)
                .fill(block_fill(p))
                .child(glyph(os_glyph, 14., p.text_muted)),
        )
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(2.)
                .child(
                    row()
                        .gap(6.)
                        .center_y()
                        .child(
                            text(d.label.clone())
                                .font(sm_medium())
                                .color(if revoked { p.text_muted } else { p.text })
                                .truncate()
                                .min_w(0.),
                        )
                        .children(d.current.then(|| tag(p, "This device", Tone::Success)))
                        .child(tag(p, &role.badge(), role.tone())),
                )
                .child(
                    styled(role.subtitle(&d.label, target), xs(), p.text_muted)
                        .truncate()
                        .min_w(0.),
                ),
        )
        .child(styled(seen, xs(), p.text_faint).single_line())
        .child(actions);

    let mut out = col()
        .key(format!("device-{}", d.device_id))
        .transition(motion::reveal())
        .w_full()
        .child(main);
    if confirming {
        let id_yes = id.clone();
        out = out.child(
            row()
                .key(format!("revoke-confirm-{id}"))
                .transition(motion::reveal())
                .w_full()
                .px(16.)
                .pb(10.)
                .gap(10.)
                .center_y()
                .child(
                    styled(role.revoke_warning(&d.label, target), xs(), p.danger)
                        .wrap()
                        .grow(1.)
                        .min_w(0.),
                )
                .child(press_button(
                    k,
                    &format!("revoke-yes-{id}"),
                    "Confirm revoke",
                    Btn::Danger,
                    None,
                    revoking,
                    move |s| confirm_revoke(s, &id_yes),
                )),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_tailnet_pairing_link_with_white_quiet_zone() {
        let link = "https://studio.tailabc123.ts.net/pair#code=7KQ2-M9XD-4TRA";
        let (side, rgba) = render_rgba(link).expect("qr encodes");
        assert!(side >= 200, "expected HiDPI side >= 200, got {side}");
        assert_eq!(rgba.len(), (side as usize) * (side as usize) * 4);
        // Top-left corner is inside the 4-module quiet zone: must be pure white.
        assert_eq!(&rgba[0..4], &LIGHT);
        // Finder pattern top-left module at (QUIET_MODULES, QUIET_MODULES) is always dark.
        let fx = QUIET_MODULES * MODULE_PX;
        let fy = QUIET_MODULES * MODULE_PX;
        let off = (fy * (side as usize) + fx) * 4;
        assert_eq!(&rgba[off..off + 4], &DARK);
    }

    #[test]
    fn empty_payload_returns_none() {
        assert!(render_rgba("").is_none());
        assert!(render_rgba("   ").is_none());
    }
}
