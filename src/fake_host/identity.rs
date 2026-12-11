use super::*;

// ------------------------------------------------ M1R4R：与宿主合同的逐条反例

/// M1R4R：**NewEpoch(None, None) 只推进 epoch / 收口播放，不清已知身份**。
/// 旧 reducer 对「新 epoch」一律 AdoptIdentity，会把 session/turn 清成 None；
/// 与宿主 hub 不一致（hub 明确保留绑定，旧 turn 继续挡迟到事件）。
#[test]
fn new_epoch_without_identity_keeps_known_bindings() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        1,
        Some("sA".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("sA".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);
    assert_eq!(ui.session.as_deref(), Some("sA"));

    host.hub.publish(FrontendEventKind::NewEpoch, 2, None, None);
    ui.poll(&rx);
    assert_eq!(ui.epoch, 2, "epoch 必须前进");
    assert!(!ui.voice_active, "NewEpoch 收口播放");
    assert_eq!(ui.session.as_deref(), Some("sA"), "NewEpoch 不得清会话绑定");
    assert_eq!(ui.turn, Some(9), "NewEpoch 不得清 turn 绑定");

    // 另一条路径：**未绑定 turn** 时（只有会话绑定），NewEpoch(None,None)
    // 也不能清会话（走 AdvanceEpoch 的「无身份」分支，与 unproven 分支分开）。
    let (services2, host2) = FakeHost::services();
    let rx2 = services2.frontend_events.subscribe(8).expect("enabled");
    host2.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sB".to_string()),
        None,
    );
    let mut ui2 = FakeUiState::default();
    ui2.poll(&rx2);
    assert_eq!(ui2.session.as_deref(), Some("sB"));
    assert_eq!(ui2.turn, None);
    host2
        .hub
        .publish(FrontendEventKind::NewEpoch, 2, None, None);
    ui2.poll(&rx2);
    assert_eq!(ui2.epoch, 2);
    assert_eq!(
        ui2.session.as_deref(),
        Some("sB"),
        "未绑定 turn 时 NewEpoch(None,None) 同样不得清会话"
    );
}

/// M1R4R：**权威新 turn 的 session=None 整体重绑到全局桶**（A→全局新 turn）。
///
/// 用合成事件走 reducer（D 仓 `--locked` 仍钉 M1R3 宿主，hub 的 publish
/// 语义尚未到 M1R4R；见 `apply_event` 的说明）。覆盖「A→全局新 turn→
/// overflow/reopen」：重绑后消费端与快照恢复都必须是全局桶，旧 turn 事件
/// 不得把绑定写回 sA。
#[test]
fn authoritative_global_turn_rebinds_and_survives_overflow_and_reopen() {
    fn ev(
        seq: u64,
        epoch: u64,
        session: Option<&str>,
        turn: Option<u64>,
        kind: FrontendEventKind,
    ) -> FrontendEvent {
        FrontendEvent {
            seq,
            epoch,
            session: session.map(str::to_string),
            turn,
            kind,
        }
    }

    let mut ui = FakeUiState::default();

    // 会话 A 的第 9 轮。
    ui.apply_event(&ev(
        1,
        1,
        Some("sA"),
        Some(9),
        FrontendEventKind::UserLine {
            text: "A 的话".to_string(),
        },
    ));
    ui.apply_event(&ev(
        2,
        1,
        Some("sA"),
        Some(9),
        FrontendEventKind::VoiceStarted,
    ));
    assert_eq!(ui.session.as_deref(), Some("sA"));
    assert_eq!(ui.turn, Some(9));
    assert!(ui.voice_active);

    // A → 全局新 turn（session=None）：权威轮次起点，整体重绑。
    ui.apply_event(&ev(
        3,
        1,
        None,
        Some(10),
        FrontendEventKind::UserLine {
            text: "全局轮".to_string(),
        },
    ));
    assert_eq!(ui.session, None, "新 turn 的全局桶必须清除 sA 绑定");
    assert_eq!(ui.turn, Some(10));

    // 溢出后的权威快照（M1R4R 宿主产出）：全局桶 + 新轮 + 开嗓。
    let authoritative = live2d_ai_mod_system::FrontendSnapshot {
        last_seq: 6,
        epoch: 1,
        session: None,
        turn: Some(10),
        voice_active: true,
    };
    ui.apply_snapshot(authoritative.clone());
    assert_eq!(ui.session, None, "overflow 快照不得回退到旧会话");
    assert_eq!(ui.turn, Some(10), "overflow 快照必须是新轮");
    assert!(ui.voice_active);

    // 旧 turn 9 的事件不得把绑定写回 sA，也不得追加文本。
    let before = ui.sentences.len();
    ui.apply_event(&ev(
        7,
        1,
        Some("sA"),
        Some(9),
        FrontendEventKind::Sentence {
            text: "迟到旧句".to_string(),
        },
    ));
    assert_eq!(ui.session, None);
    assert_eq!(ui.turn, Some(10));
    assert_eq!(ui.sentences.len(), before, "旧轮文本不得追加");
    assert_eq!(ui.stale_ignored, 1);

    // close → reopen：全新消费者按权威快照恢复同一身份（无旧绑定可比）。
    let mut reopened = FakeUiState::default();
    reopened.reopen_snapshot(authoritative);
    assert_eq!(reopened.session, None, "reopen 不得回退到 sA");
    assert_eq!(reopened.turn, Some(10));
    assert!(reopened.voice_active);
}

/// M1R4R：**turn None → Some** 绑定新轮（首见），并采用事件会话。
#[test]
fn turn_none_to_some_binds_the_new_turn() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    // 先有一条无轮事件（不绑定 turn）。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sA".to_string()),
        None,
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.turn, None);
    assert_eq!(ui.session.as_deref(), Some("sA"));

    // 首见带 turn 的权威事件：绑定 turn（AdoptIdentity）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "首轮".to_string(),
        },
        1,
        Some("sA".to_string()),
        Some(3),
    );
    ui.poll(&rx);
    assert_eq!(ui.turn, Some(3), "None → Some 必须绑定");
    assert_eq!(ui.session.as_deref(), Some("sA"));
}

/// M1R4R：**缺 turn + 显式异会话的 VoiceEnded 必须隔离**（会话隔离优先）。
/// 旧 reducer 在「缺 turn」分支只看会话是否一致——但 hub 的 unproven 会把
/// 异会话收口当「全局桶」采纳，造成 M/D 分叉；现在两边都隔离。
#[test]
fn missing_turn_foreign_voice_ended_is_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        5,
        Some("sA".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        5,
        Some("sA".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);

    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        5,
        Some("sB".to_string()),
        None,
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "异会话 VoiceEnded 不得收口当前会话");
    assert_eq!(ui.session.as_deref(), Some("sA"));
    assert_eq!(ui.turn, Some(9));
    assert_eq!(ui.stale_ignored, 1);

    // 对照：全局桶（None）的缺 turn 收口 = unproven → 收口生效、身份不动。
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 5, None, None);
    ui.poll(&rx);
    assert!(!ui.voice_active);
    assert_eq!(ui.session.as_deref(), Some("sA"));
}

/// M1R4R：**强制溢出后的权威字段与逐条增量等价**——且必须是「snapshot
/// 起作用」才能等价：VoiceEnded 与 NewEpoch 被真丢失，幸存事件本身推不出
/// 收口；不做 resync 的实现会停在 Playing（故障注入可证）。
///
/// 文本**不**等价：溢出丢掉的句子不补播（合同：前端不得自行推断/补播历史）。
#[test]
fn overflow_authoritative_state_requires_snapshot_resync() {
    let (services, host) = FakeHost::services();
    let small = services.frontend_events.subscribe(2).expect("enabled");
    let big = services.frontend_events.subscribe(16).expect("enabled");

    // 共同见证：turn 1（会话 sA）开嗓。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        1,
        Some("sA".to_string()),
        Some(1),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("sA".to_string()),
        Some(1),
    );
    let mut overflowed = FakeUiState::default();
    overflowed.poll(&small);
    let mut incremental = FakeUiState::default();
    incremental.poll(&big);
    assert!(overflowed.voice_active);
    assert!(incremental.voice_active);

    // 之后 5 条：容量 2 的 small 丢最旧 3 条（VoiceEnded、NewEpoch、S1），
    // 只留 S2/S3。**收口事实只存在于被丢的事件里**。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sA".to_string()),
        Some(1),
    );
    host.hub.publish(FrontendEventKind::NewEpoch, 2, None, None);
    for text in ["S1", "S2", "S3"] {
        host.hub.publish(
            FrontendEventKind::Sentence {
                text: text.to_string(),
            },
            2,
            Some("sA".to_string()),
            Some(1),
        );
    }

    overflowed.poll(&small);
    incremental.poll(&big);

    assert!(overflowed.resyncs >= 1, "小容量必须经历溢出");
    assert_eq!(incremental.resyncs, 0, "大容量不溢出");

    // 权威字段等价（small 只能靠 snapshot 得到）。
    assert_eq!(overflowed.epoch, incremental.epoch, "epoch 必须等价");
    assert_eq!(overflowed.session, incremental.session);
    assert_eq!(overflowed.turn, incremental.turn);
    assert_eq!(
        overflowed.voice_active, incremental.voice_active,
        "收口事实被丢弃后必须由 snapshot 收口（否则停在 Playing）"
    );
    assert!(!overflowed.voice_active);

    // 文本不补播：small 只看到幸存的两句，big 看到三句；这是合同而非缺陷。
    assert_eq!(overflowed.sentences.len(), 2, "small 只收到幸存句");
    assert_eq!(incremental.sentences.len(), 3, "big 收到全部句");
}

// ------------------------------------------------ M1R4R：与 M 的分叉对齐

/// M1R4R：**双方 turn=None 时，显式异会话的 VoiceEnded 必须隔离**。
#[test]
fn both_turnless_explicit_foreign_session_is_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("sA".to_string()),
        None,
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);
    assert_eq!(ui.session.as_deref(), Some("sA"));
    assert_eq!(ui.turn, None);

    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sB".to_string()),
        None,
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "异会话收口不得作用于当前会话");
    assert_eq!(ui.session.as_deref(), Some("sA"));
    assert_eq!(ui.stale_ignored, 1);

    // 对照：同会话收口生效。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sA".to_string()),
        None,
    );
    ui.poll(&rx);
    assert!(!ui.voice_active);
}

/// M1R4R：**更高 epoch 但 turn 未推进时不清已有会话**。
#[test]
fn higher_epoch_without_turn_advance_keeps_session() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        1,
        Some("sA".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.session.as_deref(), Some("sA"));
    assert_eq!(ui.turn, Some(5));

    host.hub
        .publish(FrontendEventKind::NewEpoch, 2, None, Some(5));
    ui.poll(&rx);
    assert_eq!(ui.epoch, 2);
    assert_eq!(ui.session.as_deref(), Some("sA"), "不得清已有会话");
    assert_eq!(ui.turn, Some(5));
}

/// M1R4R：**全局桶里的命名事件隔离**（会话三态：Unbound/Global/Named）。
#[test]
fn named_event_inside_global_turn_is_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "A".to_string(),
        },
        1,
        Some("sA".to_string()),
        Some(1),
    );
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "全局轮".to_string(),
        },
        1,
        None,
        Some(2),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.session, None);
    assert_eq!(ui.turn, Some(2));

    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("sB".to_string()),
        Some(2),
    );
    ui.poll(&rx);
    assert!(!ui.voice_active, "全局轮里的命名开嗓必须隔离");

    host.hub
        .publish(FrontendEventKind::VoiceStarted, 1, None, Some(2));
    ui.poll(&rx);
    assert!(ui.voice_active);

    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sB".to_string()),
        Some(2),
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "全局轮里的命名收口必须隔离");
    assert_eq!(ui.session, None);
}

/// M1R4R：**非 UserLine 携带未来 turn 一律隔离**。
#[test]
fn non_user_line_future_turn_is_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        1,
        Some("sA".to_string()),
        Some(5),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("sA".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);

    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("sB".to_string()),
        Some(6),
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "非 UserLine 的未来 turn 不得收口");
    assert_eq!(ui.turn, Some(5));
    assert_eq!(ui.session.as_deref(), Some("sA"));
}

/// M1R4R：**非 UserLine + 更高 epoch + 不同 turn** 不得绕过隔离。
///
/// D 旧顺序先判 epoch（AdvanceEpoch），NewEpoch(E6,sB,t10) 会整体换代；
/// M 保持旧状态。现在未来/不同 turn 的检查先于 epoch 分支。
#[test]
fn non_user_line_high_epoch_turn_mismatch_is_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        5,
        Some("sA".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        5,
        Some("sA".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);

    // NewEpoch 携带更高 epoch + 更高 turn + 异会话：隔离（M 保持旧状态）。
    host.hub.publish(
        FrontendEventKind::NewEpoch,
        6,
        Some("sB".to_string()),
        Some(10),
    );
    ui.poll(&rx);
    assert_eq!(ui.epoch, 5, "不得换代");
    assert_eq!(ui.session.as_deref(), Some("sA"));
    assert_eq!(ui.turn, Some(9));
    assert!(ui.voice_active, "不得收口");

    // VoiceStarted 同形状：不得开嗓（先收口再验）。
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 5, None, Some(9));
    ui.poll(&rx);
    assert!(!ui.voice_active);
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        6,
        Some("sB".to_string()),
        Some(10),
    );
    ui.poll(&rx);
    assert!(!ui.voice_active);
    assert_eq!(ui.session.as_deref(), Some("sA"));

    // 对照：UserLine 在更高 epoch 推进新轮 —— 合法整体重绑。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "B".to_string(),
        },
        6,
        Some("sB".to_string()),
        Some(10),
    );
    ui.poll(&rx);
    assert_eq!(ui.epoch, 6);
    assert_eq!(ui.session.as_deref(), Some("sB"));
    assert_eq!(ui.turn, Some(10));
}

/// M1R4R：**非 UserLine + 更高 epoch + 更低 turn** 也不得借 epoch 改写身份。
#[test]
fn non_user_line_high_epoch_low_turn_is_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        5,
        Some("sA".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        5,
        Some("sA".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);

    // 先合法收口，再验证「高 epoch + 低 turn 的 VoiceStarted 不能再开嗓」。
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 5, None, Some(9));
    ui.poll(&rx);
    assert!(!ui.voice_active);

    // 同会话 + 低 turn：只有 turn 检查能挡住它（异会话会被 foreign 挡）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        6,
        Some("sA".to_string()),
        Some(1),
    );
    ui.poll(&rx);
    assert!(!ui.voice_active, "不得开嗓");
    assert_eq!(ui.epoch, 5, "不得换代");
    assert_eq!(ui.session.as_deref(), Some("sA"), "不得换会话");
    assert_eq!(ui.turn, Some(9), "不得回退 turn");
}
