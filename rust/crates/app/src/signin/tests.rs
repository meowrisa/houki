//! Unit and GPUI `TestAppContext` tests for sign-in, account switcher, and server dialogs.

use super::*;
use crate::theme::{self, Palette};
use gpui::{Entity, TestAppContext, VisualTestContext};
use std::{cell::RefCell, rc::Rc};

fn setup_app(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
        crate::ui::init(cx);
    });
}

fn capture_events<V, E>(entity: &Entity<V>, cx: &mut VisualTestContext) -> Rc<RefCell<Vec<E>>>
where
    V: gpui::EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    let log = Rc::new(RefCell::new(Vec::new()));
    let keep = log.clone();
    cx.update(|_, cx| {
        let sub = cx.subscribe(entity, move |_, event: &E, _| {
            keep.borrow_mut().push(event.clone());
        });
        std::mem::forget(sub);
    });
    log
}

#[test]
fn qr_grid_validates_dimensions_and_rasterizes_sharp_modules() {
    assert!(QrGrid::new(0, vec![]).is_none());
    assert!(QrGrid::new(2, vec![true, false, true]).is_none());

    let grid = QrGrid::new(2, vec![true, false, false, true]).unwrap();
    assert!(grid.is_dark(0, 0));
    assert!(!grid.is_dark(1, 0));
    assert!(grid.is_dark(1, 1));
    assert!(!grid.is_dark(2, 0));
    assert_eq!(grid.total_modules(), 2 + QUIET_ZONE * 2);

    let img = rasterize_qr(&grid, 3);
    let side = (2 + QUIET_ZONE * 2) as u32 * 3;
    assert_eq!(img.dimensions(), (side, side));

    // Quiet zone corner is pure white.
    assert_eq!(*img.get_pixel(0, 0), image::Rgba([255, 255, 255, 255]));
    // Module (0, 0) fills exact 3x3 black pixels.
    let q = (QUIET_ZONE as u32) * 3;
    for dy in 0..3 {
        for dx in 0..3 {
            assert_eq!(*img.get_pixel(q + dx, q + dy), image::Rgba([0, 0, 0, 255]));
        }
    }
    // Every pixel in the rasterized QR is strictly pure black or pure white (zero smoothing).
    assert!(
        img.pixels().all(|p| {
            *p == image::Rgba([0, 0, 0, 255]) || *p == image::Rgba([255, 255, 255, 255])
        })
    );
}

#[test]
fn synthetic_qr_has_version_5_geometry() {
    let grid = synthetic_qr_grid(42);
    assert_eq!(grid.size, 37);
    assert!(grid.is_dark(0, 0));
    assert!(grid.is_dark(0, 6));
    assert!(grid.is_dark(6, 0));
    assert!(!grid.is_dark(1, 1));
    assert!(grid.is_dark(3, 3));
    assert_eq!(integer_module_px(&grid, 180., 1.0), 4);
    assert_eq!(integer_module_px(&grid, 180., 1.5), 6);
    assert_eq!(integer_module_px(&grid, 148., 1.0), 3);
}

#[test]
fn qr_stage_semantics_and_button_labels() {
    assert!(!QrStage::Idle.is_started());
    assert_eq!(QrStage::Idle.button_label(), "Show QR code");
    assert_eq!(QrStage::Idle.tone(), StatusTone::Neutral);

    assert!(QrStage::Connecting.is_started());
    assert!(QrStage::Connecting.is_active());
    assert_eq!(QrStage::Connecting.button_label(), "Refresh QR code");
    assert_eq!(QrStage::Connecting.tone(), StatusTone::Progress);

    let scanned = QrStage::Scanned {
        username: "Mika".into(),
    };
    assert!(scanned.default_message().contains("Scanned as @Mika"));
    assert_eq!(scanned.tone(), StatusTone::Progress);

    assert_eq!(QrStage::Approved.tone(), StatusTone::Good);
    assert_eq!(
        QrStage::Expired {
            detail: String::new()
        }
        .tone(),
        StatusTone::Error
    );
    assert_eq!(
        QrStage::Failed {
            detail: "Challenge".into()
        }
        .default_message(),
        "Challenge"
    );
}

#[test]
fn credential_and_mfa_validation() {
    assert!(validate_credentials("", "pw").is_err());
    assert!(validate_credentials("   ", "pw").is_err());
    assert!(validate_credentials("mika@example.org", "").is_err());
    assert!(validate_credentials("mika@example.org", &"x".repeat(MAX_PASSWORD_LEN + 1)).is_err());
    let (login, pw) = validate_credentials("  mika@example.org  ", "correct-horse").unwrap();
    assert_eq!(login, "mika@example.org");
    assert_eq!(pw, "correct-horse");

    assert!(validate_mfa_code("").is_err());
    assert!(validate_mfa_code("   ").is_err());
    assert!(validate_mfa_code(&"1".repeat(MAX_MFA_CODE_LEN + 1)).is_err());
    assert_eq!(validate_mfa_code(" 123456 ").unwrap(), "123456");
}

#[test]
fn invite_code_and_server_validation() {
    assert_eq!(parse_invite_code("abc123"), Some("abc123".into()));
    assert_eq!(
        parse_invite_code("https://discord.gg/cool-server_1"),
        Some("cool-server_1".into())
    );
    assert_eq!(
        parse_invite_code("discord.gg/abc123?foo=bar"),
        Some("abc123".into())
    );
    assert_eq!(
        parse_invite_code("https://discord.com/invite/xyz99"),
        Some("xyz99".into())
    );
    assert_eq!(
        parse_invite_code("http://canary.discord.com/invite/test_2"),
        Some("test_2".into())
    );
    assert_eq!(parse_invite_code("https://evil.example/abc123"), None);
    assert_eq!(parse_invite_code("ftp://discord.gg/abc123"), None);
    assert_eq!(parse_invite_code("a"), None);
    assert_eq!(parse_invite_code("bad code!"), None);
    assert_eq!(parse_invite_code(&"a".repeat(301)), None);

    assert!(validate_server_name("a").is_err());
    assert!(validate_server_name(&"x".repeat(101)).is_err());
    assert_eq!(
        validate_server_name("  Nightshift  ").unwrap(),
        "Nightshift"
    );

    assert_eq!(validate_nickname("   ").unwrap(), None);
    assert_eq!(validate_nickname("  Mika  ").unwrap(), Some("Mika".into()));
    assert!(validate_nickname(&"n".repeat(33)).is_err());
}

#[test]
fn invite_preview_counts_label() {
    let mut preview = InvitePreview {
        code: "abc".into(),
        guild_id: "1".into(),
        guild_name: "nightshift".into(),
        channel_name: "general".into(),
        inviter_name: "Rowan".into(),
        members: 1,
        online: 0,
        expires_label: String::new().into(),
    };
    assert_eq!(preview.initial(), "N");
    assert_eq!(preview.counts_label(), "1 member");

    preview.members = 1234;
    preview.online = 56;
    assert_eq!(preview.counts_label(), "1,234 members  ·  56 online");
}

#[gpui::test]
fn opening_signin_never_emits_qr_start_until_clicked(cx: &mut TestAppContext) {
    setup_app(cx);
    let (view, cx) =
        cx.add_window_view(|window, cx| SignInView::new(SignInModel::startup(), window, cx));
    let events = capture_events(&view, cx);

    // Draw multiple frames while idle: must NEVER emit StartQr.
    cx.update(|window, cx| {
        for _ in 0..3 {
            window.draw(cx).clear(cx);
        }
    });
    assert!(
        !events.borrow().contains(&SignInEvent::StartQr),
        "startup SignInView must never auto-start QR"
    );
    assert_eq!(
        view.read_with(cx, |v, _| v.model().qr_stage.clone()),
        QrStage::Idle
    );

    // Continue offline also never starts QR.
    view.update(cx, |v, cx| v.continue_offline(cx));
    assert_eq!(*events.borrow(), vec![SignInEvent::ContinueOffline]);

    // Explicit click on "Show QR code" emits StartQr exactly once.
    view.update(cx, |v, cx| v.request_qr(cx));
    assert_eq!(
        events
            .borrow()
            .iter()
            .filter(|e| **e == SignInEvent::StartQr)
            .count(),
        1
    );
    assert_eq!(
        view.read_with(cx, |v, _| v.model().qr_stage.clone()),
        QrStage::Connecting
    );
}

#[gpui::test]
fn add_account_switching_to_qr_tab_never_auto_starts_and_leaving_cancels(cx: &mut TestAppContext) {
    setup_app(cx);
    let (view, cx) =
        cx.add_window_view(|window, cx| SignInView::new(SignInModel::add_account(), window, cx));
    let events = capture_events(&view, cx);

    assert_eq!(
        view.read_with(cx, |v, _| v.model().tab),
        AddAccountTab::Email
    );

    // Switching to QR tab alone must NOT start QR.
    view.update(cx, |v, cx| v.select_tab(AddAccountTab::Qr, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(events.borrow().is_empty());

    // Explicit request starts QR.
    view.update(cx, |v, cx| v.request_qr(cx));
    assert_eq!(*events.borrow(), vec![SignInEvent::StartQr]);

    // Leaving QR tab while active cancels it.
    view.update(cx, |v, cx| v.select_tab(AddAccountTab::Email, cx));
    assert_eq!(
        *events.borrow(),
        vec![SignInEvent::StartQr, SignInEvent::CancelQr]
    );
}

#[gpui::test]
fn email_mfa_and_cooldown_flow(cx: &mut TestAppContext) {
    setup_app(cx);
    let (view, cx) =
        cx.add_window_view(|window, cx| SignInView::new(SignInModel::startup(), window, cx));
    let events = capture_events(&view, cx);

    // Empty submit validates locally without emitting SubmitEmail.
    view.update(cx, |v, cx| v.submit_email(cx));
    assert!(events.borrow().is_empty());
    assert_eq!(
        view.read_with(cx, |v, _| v.model().email_tone),
        StatusTone::Error
    );

    // Valid submit emits SubmitEmail and enters busy state.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_email("mfa@example.org", window, cx);
            v.set_password("correct-horse", window, cx);
            v.submit_email(cx);
        });
    });
    assert_eq!(
        *events.borrow(),
        vec![SignInEvent::SubmitEmail {
            login: "mfa@example.org".into(),
            password: "correct-horse".into(),
        }]
    );
    assert!(view.read_with(cx, |v, _| v.model().busy));

    // Cooldown blocks further submissions.
    view.update(cx, |v, cx| {
        v.set_busy(false, cx);
        v.set_cooldown(Some(12), cx);
        v.submit_email(cx);
    });
    assert_eq!(events.borrow().len(), 1);
    assert!(
        view.read_with(cx, |v, _| v.model().cooldown_message())
            .unwrap()
            .contains("12s")
    );

    // Clear cooldown, transition to MFA with TOTP + SMS.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_cooldown(None, cx);
            v.set_mfa(
                Some(MfaPrompt::new("ticket-1", "inst-1", true, true, true)),
                window,
                cx,
            );
            v.submit_mfa(cx);
        });
    });
    // Empty MFA code rejected locally.
    assert_eq!(events.borrow().len(), 1);

    // SMS send emits SendSms.
    view.update(cx, |v, cx| v.send_sms(cx));
    assert_eq!(
        events.borrow().last(),
        Some(&SignInEvent::SendSms {
            ticket: "ticket-1".into()
        })
    );

    // Valid MFA code emits SubmitMfa.
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_busy(false, cx);
            v.set_mfa_code("123456", window, cx);
            v.submit_mfa(cx);
        });
    });
    assert_eq!(
        events.borrow().last(),
        Some(&SignInEvent::SubmitMfa {
            method: MfaMethod::Totp,
            ticket: "ticket-1".into(),
            login_instance_id: "inst-1".into(),
            code: "123456".into(),
        })
    );
}

#[gpui::test]
fn account_labels_and_popover_render(cx: &mut TestAppContext) {
    setup_app(cx);
    let demo = AccountsModel {
        is_demo: true,
        ..Default::default()
    };
    assert_eq!(demo.trigger_label(), "Local demo");
    assert_eq!(demo.header_label(), "Local demo");

    let mut mika = AccountRow::new("1", "Mika", "mika", "Inactive");
    mika.has_session = true;
    let mut rowan = AccountRow::new("2", "Rowan", "rowan", "Signed in");
    rowan.is_current = true;
    let signed_in = AccountsModel {
        accounts: vec![mika, rowan],
        is_demo: false,
        pending: false,
        notice: "".into(),
    };
    assert_eq!(signed_in.trigger_label(), "Rowan  ▾");
    assert_eq!(signed_in.header_label(), "Currently signed in as Rowan");

    let (menu, cx) = cx.add_window_view(|_, cx| AccountMenuPopover::new(signed_in.clone(), cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        menu.read_with(cx, |m, _| m.model().header_label()),
        "Currently signed in as Rowan"
    );

    let (dialog, cx) = cx.add_window_view(|_, cx| AccountsDialog::new(signed_in, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(dialog.read_with(cx, |d, _| d.model().accounts.len()), 2);
}

#[gpui::test]
fn join_create_leave_nickname_and_invite_dialogs(cx: &mut TestAppContext) {
    setup_app(cx);

    // Join / Create server dialog
    let (join, cx) = cx.add_window_view(|window, cx| {
        JoinServerDialog::new(JoinServerModel::default(), window, cx)
    });
    let join_events = capture_events(&join, cx);

    cx.update(|window, cx| {
        join.update(cx, |d, cx| {
            d.set_invite_text("https://evil.example/nope", window, cx);
            d.check_invite(cx);
        });
    });
    assert!(join_events.borrow().is_empty());
    assert_eq!(
        join.read_with(cx, |d, _| d.model().status_tone),
        StatusTone::Error
    );

    cx.update(|window, cx| {
        join.update(cx, |d, cx| {
            d.set_invite_text("https://discord.gg/nightshift", window, cx);
            d.check_invite(cx);
        });
    });
    assert_eq!(
        *join_events.borrow(),
        vec![JoinServerEvent::CheckInvite("nightshift".into())]
    );

    join.update(cx, |d, cx| {
        d.set_busy(false, cx);
        d.join_invite(cx);
    });
    assert_eq!(
        join_events.borrow().last(),
        Some(&JoinServerEvent::JoinInvite("nightshift".into()))
    );

    cx.update(|window, cx| {
        join.update(cx, |d, cx| {
            d.set_busy(false, cx);
            d.set_server_name_text("Pixel Studio", window, cx);
            d.create_server(cx);
        });
    });
    assert_eq!(
        join_events.borrow().last(),
        Some(&JoinServerEvent::CreateServer("Pixel Studio".into()))
    );

    // Leave server dialog
    let (leave, cx) = cx.add_window_view(|_, cx| LeaveServerDialog::new("42", "Pixel Studio", cx));
    let leave_events = capture_events(&leave, cx);
    leave.update(cx, |d, cx| d.confirm(cx));
    assert_eq!(
        *leave_events.borrow(),
        vec![LeaveServerEvent::Confirm {
            guild_id: "42".into()
        }]
    );

    // Server nickname dialog
    let (nick, cx) = cx.add_window_view(|window, cx| {
        ServerNicknameDialog::new("42", "Pixel Studio", "OldNick", window, cx)
    });
    let nick_events = capture_events(&nick, cx);
    cx.update(|window, cx| {
        nick.update(cx, |d, cx| {
            d.set_nickname_text("NewNick", window, cx);
            d.save(cx);
        });
    });
    assert_eq!(
        *nick_events.borrow(),
        vec![ServerNicknameEvent::Save {
            guild_id: "42".into(),
            nickname: Some("NewNick".into()),
        }]
    );
    cx.update(|window, cx| {
        nick.update(cx, |d, cx| {
            // Nothing more is asked for before the answer.
            d.reset(window, cx);
            assert_eq!(nick_events.borrow().len(), 1);
            d.fail("No.", cx);
            assert_eq!(&**d.error(), "No.");
            d.reset(window, cx);
        });
    });
    assert_eq!(
        nick_events.borrow().last(),
        Some(&ServerNicknameEvent::Save {
            guild_id: "42".into(),
            nickname: None,
        })
    );

    // Create invite dialog (including 2-step revoke confirmation)
    let model = CreateInviteModel::new(
        "42",
        "Pixel Studio",
        vec![InviteChannel {
            id: "100".into(),
            label: "#general".into(),
        }],
        0,
        true,
    );
    let (invite, cx) = cx.add_window_view(|window, cx| CreateInviteDialog::new(model, window, cx));
    let inv_events = capture_events(&invite, cx);
    invite.update(cx, |d, cx| d.create_invite(cx));
    assert_eq!(
        *inv_events.borrow(),
        vec![CreateInviteEvent::Create {
            guild_id: "42".into(),
            channel_id: "100".into(),
        }]
    );
    cx.update(|window, cx| {
        invite.update(cx, |d, cx| {
            d.set_created_code("abcd1234", window, cx);
            d.copy_link(cx);
            d.request_revoke(cx); // first click asks to confirm
            d.request_revoke(cx); // second click emits Revoke
        });
    });
    assert_eq!(
        *inv_events.borrow(),
        vec![
            CreateInviteEvent::Create {
                guild_id: "42".into(),
                channel_id: "100".into(),
            },
            CreateInviteEvent::Copy("https://discord.gg/abcd1234".into()),
            CreateInviteEvent::Revoke {
                guild_id: "42".into(),
                code: "abcd1234".into(),
            },
        ]
    );
}
