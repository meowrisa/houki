//! Hidden-window screenshots for the sign-in and account dialogs.
//!
//! `cargo run -p aaacord --features shots --example signin_shots`

use aaacord::{
    art,
    frame::{self, Frame},
    icons,
    signin::{
        AccountRow, AccountsDialog, AccountsModel, AddAccountTab, InvitePreview, JoinServerDialog,
        JoinServerModel, QrStage, SignInModel, SignInView, StatusTone, synthetic_qr_grid,
    },
    theme::{self, Palette},
};
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, Entity, FocusHandle, IntoElement, Render,
    SharedString, Window, WindowOptions, point, px, size,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

struct FramedHost<V: Render + 'static> {
    title: SharedString,
    focus: FocusHandle,
    view: Entity<V>,
    compact: bool,
}

impl<V: Render + 'static> Render for FramedHost<V> {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let icon = art::icon(cx, 16);
        Frame::new(self.title.clone(), &self.focus, self.view.clone())
            .icon(icon)
            .compact(self.compact)
            .active(true)
    }
}

async fn settle(window: gpui::AnyWindowHandle, cx: &mut AsyncApp) {
    for _ in 0..4 {
        cx.background_executor()
            .timer(Duration::from_millis(40))
            .await;
        let _ = window.update(cx, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn capture<V: Render + 'static>(
    out: &Path,
    filename: &str,
    title: &'static str,
    width: f32,
    height: f32,
    light: bool,
    compact: bool,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    cx: &mut AsyncApp,
) -> Result<gpui::AnyWindowHandle, String> {
    let wanted = size(px(width), px(height));
    let options = WindowOptions {
        show: false,
        focus: false,
        ..frame::window_options(
            title,
            Bounds::new(point(px(0.), px(0.)), wanted),
            size(px(100.), px(100.)),
        )
    };
    let opening = cx.update(|cx| {
        theme::install(cx, Palette::Relay, light);
        cx.open_window(options, move |window, cx| {
            window.resize(wanted);
            let view = build(window, cx);
            let focus = cx.focus_handle();
            let host = cx.new(|_| FramedHost {
                title: title.into(),
                focus,
                view,
                compact,
            });
            cx.new(|cx| gpui_component::Root::new(host, window, cx))
        })
    });
    let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
    settle(window, cx).await;
    let image = window
        .update(cx, |_, window, _| window.render_to_image())
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let path = out.join(filename);
    image.save(&path).map_err(|e| e.to_string())?;
    println!("{} {}x{}", path.display(), image.width(), image.height());
    Ok(window)
}

fn main() {
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("shots");
    gpui_platform::application()
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
            aaacord::init(cx, Palette::Relay, false);
            cx.spawn(async move |cx| {
                if let Err(e) = std::fs::create_dir_all(&out) {
                    eprintln!("mkdir {}: {e}", out.display());
                    cx.update(|cx| cx.quit());
                    return;
                }

                let shots: Vec<Result<gpui::AnyWindowHandle, String>> = vec![
                    // Startup sign-in dark & light (idle, explicit "Show QR code" button)
                    capture(
                        &out,
                        "signin-start-dark.png",
                        "Sign in - Houki",
                        640.,
                        342.,
                        false,
                        false,
                        |window, cx| cx.new(|cx| SignInView::new(SignInModel::startup(), window, cx)),
                        cx,
                    )
                    .await,
                    capture(
                        &out,
                        "signin-start-light.png",
                        "Sign in - Houki",
                        640.,
                        342.,
                        true,
                        false,
                        |window, cx| cx.new(|cx| SignInView::new(SignInModel::startup(), window, cx)),
                        cx,
                    )
                    .await,
                    // The longest user name Discord allows has to wrap inside the QR column.
                    capture(
                        &out,
                        "signin-scanned-dark.png",
                        "Sign in - Houki",
                        640.,
                        342.,
                        false,
                        false,
                        |window, cx| {
                            cx.new(|cx| {
                                let mut view = SignInView::new(SignInModel::startup(), window, cx);
                                view.set_qr_state(
                                    QrStage::Scanned {
                                        username: "a_user_name_of_thirty_two_letters".into(),
                                    },
                                    Some(synthetic_qr_grid(7)),
                                    cx,
                                );
                                view
                            })
                        },
                        cx,
                    )
                    .await,
                    // Add account Email tab dark (with verification challenge error) & light
                    capture(
                        &out,
                        "signin-email-dark.png",
                        "Add account - Houki",
                        440.,
                        310.,
                        false,
                        false,
                        |window, cx| {
                            cx.new(|cx| {
                                let mut view =
                                    SignInView::new(SignInModel::add_account(), window, cx);
                                view.set_email("captcha@example.org", window, cx);
                                view.set_password("correct-horse", window, cx);
                                view.set_email_status(
                                    "Discord requires a verification challenge. Complete sign-in in Discord or use QR code.",
                                    StatusTone::Error,
                                    cx,
                                );
                                view
                            })
                        },
                        cx,
                    )
                    .await,
                    capture(
                        &out,
                        "signin-email-light.png",
                        "Add account - Houki",
                        440.,
                        290.,
                        true,
                        false,
                        |window, cx| {
                            cx.new(|cx| SignInView::new(SignInModel::add_account(), window, cx))
                        },
                        cx,
                    )
                    .await,
                    // Add account QR tab dark & light (synthetic crisp Version 5 QR matrix)
                    capture(
                        &out,
                        "signin-qr-dark.png",
                        "Add account - Houki",
                        440.,
                        318.,
                        false,
                        false,
                        |window, cx| {
                            cx.new(|cx| {
                                let mut view =
                                    SignInView::new(SignInModel::add_account(), window, cx);
                                view.select_tab(AddAccountTab::Qr, cx);
                                view.set_qr_state(
                                    QrStage::WaitingForScan,
                                    Some(synthetic_qr_grid(0xAA4C_02D0)),
                                    cx,
                                );
                                view
                            })
                        },
                        cx,
                    )
                    .await,
                    capture(
                        &out,
                        "signin-qr-light.png",
                        "Add account - Houki",
                        440.,
                        318.,
                        true,
                        false,
                        |window, cx| {
                            cx.new(|cx| {
                                let mut view =
                                    SignInView::new(SignInModel::add_account(), window, cx);
                                view.select_tab(AddAccountTab::Qr, cx);
                                view.set_qr_state(
                                    QrStage::WaitingForScan,
                                    Some(synthetic_qr_grid(0xAA4C_02D0)),
                                    cx,
                                );
                                view
                            })
                        },
                        cx,
                    )
                    .await,
                    // Accounts dialog dark
                    capture(
                        &out,
                        "signin-accounts-dark.png",
                        "Accounts - Houki",
                        496.,
                        236.,
                        false,
                        false,
                        |_, cx| {
                            let mut mika = AccountRow::new("1", "Mika", "mika", "Inactive");
                            mika.has_session = true;
                            let mut rowan = AccountRow::new("2", "Rowan", "rowan", "Signed in");
                            rowan.is_current = true;
                            let model = AccountsModel {
                                accounts: vec![mika, rowan],
                                is_demo: false,
                                pending: false,
                                notice: "".into(),
                            };
                            cx.new(|cx| AccountsDialog::new(model, cx))
                        },
                        cx,
                    )
                    .await,
                    // Join / Create server dialog dark with invite preview card
                    capture(
                        &out,
                        "signin-join-dark.png",
                        "Add a server - Houki",
                        480.,
                        536.,
                        false,
                        false,
                        |window, cx| {
                            let model = JoinServerModel {
                                preview: Some(InvitePreview {
                                    code: "nightshift".into(),
                                    guild_id: "100".into(),
                                    guild_name: "Nightshift Studio".into(),
                                    channel_name: "pixel-art".into(),
                                    inviter_name: "Rowan".into(),
                                    members: 148,
                                    online: 29,
                                    expires_label: "".into(),
                                }),
                                status: "Invite looks good.".into(),
                                status_tone: StatusTone::Good,
                                busy: false,
                            };
                            cx.new(|cx| {
                                let mut dialog = JoinServerDialog::new(model, window, cx);
                                dialog.set_invite_text("https://discord.gg/nightshift", window, cx);
                                dialog
                            })
                        },
                        cx,
                    )
                    .await,
                ];

                let mut handles = Vec::new();
                for res in shots {
                    match res {
                        Ok(handle) => handles.push(handle),
                        Err(err) => eprintln!("shot failed: {err}"),
                    }
                }
                drop(handles);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
