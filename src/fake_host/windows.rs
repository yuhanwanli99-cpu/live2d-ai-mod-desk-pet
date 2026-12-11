use super::*;

#[test]
fn fresh_consumer_reopen_adopts_authoritative_snapshot() {
    let (services, host) = FakeHost::services();
    // 宿主正在播放第 4 代、会话 s4、turn 8（身份由 UserLine 建立）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        4,
        Some("s4".to_string()),
        Some(8),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        4,
        Some("s4".to_string()),
        Some(8),
    );
    // 全新消费者（FakeUiState::default，无任何旧绑定）订阅 + reopen：
    let rx = services.frontend_events.subscribe(4).expect("enabled");
    let mut ui = FakeUiState::default();
    ui.reopen(&rx);
    // 无条件采纳快照 → 直接拿到权威状态（含 Playing=true）。
    assert!(ui.voice_active, "全新消费者按快照恢复播放态");
    assert_eq!(ui.epoch, 4);
    assert_eq!(ui.session.as_deref(), Some("s4"));
    assert_eq!(ui.turn, Some(8));
    assert_eq!(ui.resyncs, 1);
    // 历史不重放。
    assert!(ui.sentences.is_empty());
    assert_eq!(ui.last_user_line, None);
}

/// close → reopen 全周期（M1R2 扩充）：
/// 1) 播放中关窗（close）→ 之后的 publish **不积累**（重开拿不到旧事件）；
/// 2) 宿主**仍在播放**时重开 → 快照恢复 Playing=true（旧测试只验了
///    「已收口 → false」，没验恢复播放）；
/// 3) 重开后**再 poll 一帧**（无新事件）→ 旧文本不得凭空重放；
/// 4) 重开后的新事件正常消费。
#[test]
fn close_then_reopen_restores_playback_state_from_snapshot() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(4).expect("enabled");

    // 播放中关窗：先 UserLine 建立身份，再 VoiceStarted（UI Playing）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(1),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(1),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active, "前置：关窗时正在播放");

    rx.close();
    // 关窗期间宿主继续发声（还没收口）。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "关窗期间的一句".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(1),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(1),
    );
    // 关窗的旧接收端：恒 None（非空断言：逐条排空也要是空的）。
    let mut drained = 0;
    while rx.try_recv().is_some() {
        drained += 1;
    }
    assert_eq!(drained, 0, "close 后不得再消费任何事件");

    // 第一段重开：宿主此刻在播另一句（快照 voice_active=true）——
    // 重开必须恢复 Playing，而不是默认静音。turn 2 由 UserLine 推进。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "第二轮".to_string(),
        },
        2,
        Some("s1".to_string()),
        Some(2),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s1".to_string()),
        Some(2),
    );
    let rx2 = services.frontend_events.subscribe(4).expect("enabled");
    ui.reopen(&rx2);
    assert_eq!(ui.resyncs, 1);
    assert!(
        ui.voice_active,
        "重开以快照恢复：宿主仍在播放 → Playing=true"
    );
    assert_eq!(ui.epoch, 2, "快照身份恢复");

    // 重开后再 poll 一帧（无新事件）：关窗期间的旧文本不得重放。
    ui.poll(&rx2);
    assert!(
        ui.consumed_kinds.is_empty(),
        "重开订阅不重放历史（本帧无新事件）"
    );
    assert!(
        !ui.sentences.iter().any(|s| s.contains("关窗期间")),
        "关窗期间的事件不得在任何路径重放"
    );
    assert!(ui.voice_active, "无新事件时播放态保持");

    // 重开后的新事件正常消费。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        2,
        Some("s1".to_string()),
        Some(2),
    );
    ui.poll(&rx2);
    assert!(!ui.voice_active, "重开后新事件正常生效");
}
