use super::*;

#[tokio::test]
async fn an_admin_sees_the_load_and_nobody_else_does() {
    let state = admin_state();
    let lo = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut ann = connect(&state, "ann", lo).await;
    let mut bob = connect(&state, "bob", lo).await;
    settled(&mut ann).await;
    settled(&mut bob).await;
    bob.send(&ClientMessage::AdminLoad).await;
    let refused = bob
        .expect("AdminError", |m| {
            matches!(m, ServerMessage::AdminError { .. })
        })
        .await;
    assert!(matches!(refused, ServerMessage::AdminError { .. }));
    ann.send(&ClientMessage::AdminLogin {
        token: "test-admin-token".into(),
    })
    .await;
    settled(&mut ann).await;
    ann.send(&ClientMessage::AdminLoad).await;
    let got = ann
        .expect("AdminLoad", |m| {
            matches!(m, ServerMessage::AdminLoad { .. })
        })
        .await;
    let ServerMessage::AdminLoad { report } = got else {
        unreachable!()
    };
    assert_eq!((report.online, report.lobby, report.in_rooms), (2, 2, 0));
    assert_eq!(report.live_lobby, 2000);
    assert_eq!(report.video_budget_kbps, 1_000_000);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
}
