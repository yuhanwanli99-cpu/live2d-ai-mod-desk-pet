use super::*;

#[test]
fn fake_ui_driver_tracks_a_normal_turn_with_identity() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "你好".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(7),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "第一句".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(7),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(7),
    );

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);
    assert_eq!(ui.last_user_line.as_deref(), Some("你好"));
    assert_eq!(ui.sentences, vec!["第一句".to_string()]);
    assert_eq!(ui.epoch, 1);
    assert_eq!(ui.session.as_deref(), Some("s1"));
    assert_eq!(ui.turn, Some(7));
    assert_eq!(ui.stale_ignored, 0);

    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(7),
    );
    ui.poll(&rx);
    assert!(!ui.voice_active, "VoiceEnded 后必须收口");
    assert_eq!(ui.resyncs, 0, "正常路径不触发 resync");
}

/// M1R2：同 epoch 内**新 turn 的另一会话**事件 = 合法换会话（用户切到
/// 会话 B 发了新消息），必须接受并重绑——旧 reducer 把它误判成 foreign
/// 隔离掉，UI 永远停在旧会话。
#[test]
fn same_epoch_session_switch_with_newer_turn_is_legitimate() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");

    // 会话 A 的第 7 轮。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "会话A的话".to_string(),
        },
        1,
        Some("sess-a".to_string()),
        Some(7),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.session.as_deref(), Some("sess-a"));

    // 同 epoch、会话 B 的**新**轮（turn 8）：合法换会话。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "会话B的新消息".to_string(),
        },
        1,
        Some("sess-b".to_string()),
        Some(8),
    );
    ui.poll(&rx);
    assert_eq!(ui.stale_ignored, 0, "合法换会话不得被隔离");
    assert_eq!(ui.session.as_deref(), Some("sess-b"), "绑定到新会话");
    assert_eq!(ui.turn, Some(8));
    assert_eq!(ui.last_user_line.as_deref(), Some("会话B的新消息"));
}

/// M1R2：**旧 turn** 的事件不得回写——文本不追加、不得点亮发声、
/// epoch/session/turn 绑定不得回退（旧 reducer 无 turn 比较，旧轮的
/// Sentence / VoiceStarted 都能改新轮状态）。
#[test]
fn stale_turn_events_cannot_write_back_into_new_turn() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    // 推进到 turn 5 并收口（turn 由 UserLine 建立）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(5),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(5),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(!ui.voice_active);
    assert_eq!(ui.turn, Some(5));

    // 旧轮（turn 4）的 Sentence + VoiceStarted：全部隔离。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "旧轮迟到的一句".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(4),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(4),
    );
    ui.poll(&rx);

    assert_eq!(ui.stale_ignored, 2, "旧轮事件全部隔离");
    assert!(ui.sentences.is_empty(), "旧轮文本不得追加");
    assert!(!ui.voice_active, "旧轮 VoiceStarted 不得点亮发声");
    assert_eq!(ui.turn, Some(5), "turn 绑定不得回退");
    assert_eq!(ui.epoch, 1);
}

/// M1R2：`session=None` 不是通配符——匿名事件按当前绑定解释、生效但
/// **不重绑**；带别的会话 id 的事件在无法比 turn 时宁可隔离（防混合身份）。
#[test]
fn none_session_is_not_a_wildcard() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "绑定会话".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(3),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.session.as_deref(), Some("s1"));

    // 同轮匿名事件（session=None）：按当前绑定解释，生效但不重绑。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "匿名同轮的一句".to_string(),
        },
        1,
        None,
        Some(3),
    );
    ui.poll(&rx);
    assert_eq!(ui.sentences, vec!["匿名同轮的一句".to_string()]);
    assert_eq!(ui.session.as_deref(), Some("s1"), "None 不得改写绑定");
    assert_eq!(ui.stale_ignored, 0);

    // 完全匿名（无 session 无 turn）但 epoch 匹配：同上，生效不重绑。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "彻底匿名的行".to_string(),
        },
        1,
        None,
        None,
    );
    ui.poll(&rx);
    assert_eq!(ui.last_user_line.as_deref(), Some("彻底匿名的行"));
    assert_eq!(ui.session.as_deref(), Some("s1"));

    // **旧 turn** 的匿名 Sentence（None 也救不了旧轮）：隔离——匿名不是
    // 通配符，不得借 None 把旧轮文本写进当前会话状态。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "旧轮匿名的一句".to_string(),
        },
        1,
        None,
        Some(2),
    );
    ui.poll(&rx);
    assert_eq!(ui.stale_ignored, 1, "旧 turn 的匿名事件必须隔离");
    assert!(
        !ui.sentences.iter().any(|s| s.contains("旧轮匿名")),
        "旧轮匿名文本不得写入"
    );

    // 无法比 turn 的**异会话**事件：隔离（宁可拒掉也不混合身份）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "别会话的匿名turn事件".to_string(),
        },
        1,
        Some("s2".to_string()),
        None,
    );
    ui.poll(&rx);
    assert_eq!(ui.stale_ignored, 2);
    assert_eq!(ui.session.as_deref(), Some("s1"));
    assert_eq!(ui.last_user_line.as_deref(), Some("彻底匿名的行"));
}

/// M1R2 真实溢出反例：VoiceStarted 已被消费（UI 进入 Playing）之后，
/// 发布 VoiceEnded → NewEpoch → Sentence ×2（容量 2）。
/// **被挤掉的是 VoiceEnded 与 NewEpoch**（以 `consumed_kinds` 证明存活
/// 的只有两条 Sentence）；残余不可信，快照收口并恢复完整身份。
#[test]
fn overflow_resync_recovers_identity_and_closes_playing() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");

    // 第 3 轮、会话 s2、turn 9：先 UserLine 建立身份，再 VoiceStarted。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        3,
        Some("s2".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        3,
        Some("s2".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active, "前置：UI 已进入 Playing");

    // 权威 UserLine 推进到 turn 10（会话换到 s3），随后 VoiceEnded / NewEpoch
    // 与两条 Sentence 一起塞进容量 2：前 3 条（UserLine/VoiceEnded/NewEpoch）
    // 被挤出，存活两条 Sentence。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "下一轮".to_string(),
        },
        3,
        Some("s3".to_string()),
        Some(10),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        3,
        Some("s3".to_string()),
        Some(10),
    );
    host.hub.publish(FrontendEventKind::NewEpoch, 4, None, None);
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子甲".to_string(),
        },
        4,
        Some("s3".to_string()),
        Some(10),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子乙".to_string(),
        },
        4,
        Some("s3".to_string()),
        Some(10),
    );

    ui.poll(&rx);
    // 反例证明：存活的两条都是 Sentence——VoiceEnded 与 NewEpoch 确实被挤出
    //（UserLine 也一并丢失）。
    assert_eq!(ui.consumed_kinds.len(), 2);
    assert!(
        ui.consumed_kinds
            .iter()
            .all(|k| matches!(k, FrontendEventKind::Sentence { .. })),
        "存活事件必须只有 Sentence（VoiceEnded/NewEpoch 已被挤出），got: {:?}",
        ui.consumed_kinds
    );
    // 收口：不得永久 Playing。
    assert!(!ui.voice_active, "快照收口：不得卡在 Playing");
    // 快照身份恢复：epoch=4（最后发布的 Sentence 乙）、session/turn 同源。
    assert_eq!(ui.epoch, 4, "快照必须恢复最新 epoch");
    assert_eq!(ui.session.as_deref(), Some("s3"));
    assert_eq!(ui.turn, Some(10));
    assert!(ui.resyncs >= 1, "溢出必须触发 resync");
}

/// M1R3：快照身份由**宿主保证单调权威**——迟到的旧身份事件（epoch 3）
/// 即使是最后一次发布，hub 也不让它改写快照。消费端 resync 无条件采纳
/// 快照即可得到正确身份（旧合同「消费端自行防回退」已废弃——那对
/// 全新订阅者根本无法保证）。
#[test]
fn snapshot_identity_is_host_authoritative() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");

    // UI 正常推进到 epoch 5 / s5 / turn 9（身份由 UserLine 建立）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        5,
        Some("s5".to_string()),
        Some(9),
    );
    host.hub.publish(FrontendEventKind::NewEpoch, 5, None, None);
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(
        (ui.epoch, ui.session.as_deref(), ui.turn),
        (5, Some("s5"), Some(9))
    );

    // 宿主异常时序：两条新代事件后，**最后一条**发布的是迟到的旧身份
    // 事件（epoch 3 的 VoiceEnded）——容量 2 → 溢出。宿主单调权威：
    // 这条旧事件对快照完全无效。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子甲".to_string(),
        },
        5,
        Some("s5".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子乙".to_string(),
        },
        5,
        Some("s5".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded, // 迟到的旧代收口（最后发布）
        3,
        Some("s3".to_string()),
        Some(7),
    );

    ui.poll(&rx);
    // 溢出 → 快照 resync：快照身份仍是权威的 (5, s5, 9)——宿主拒绝了
    // 旧事件的改写，消费端无条件采纳也是对的。
    assert!(ui.resyncs >= 1);
    assert_eq!(ui.epoch, 5, "宿主权威：旧事件不得改写快照 epoch");
    assert_eq!(ui.session.as_deref(), Some("s5"));
    assert_eq!(ui.turn, Some(9));
    // voice_active 取快照（NewEpoch 已收口 → false）。
    assert!(!ui.voice_active);
}

/// M1R3 反例一：**旧 VoiceStarted 快照**——当前代已收口后，迟到的旧代
/// VoiceStarted 不得经快照让新轮重新进入 Playing（旧合同下消费端只采
/// voice_active、不比身份，会踩这个坑；现在宿主直接拒绝旧事件）。
#[test]
fn stale_voice_started_cannot_reopen_playing_via_snapshot() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");

    // 当前代：先 UserLine 建立 turn 11，再开嗓 → 收口。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        6,
        Some("s6".to_string()),
        Some(11),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        6,
        Some("s6".to_string()),
        Some(11),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        6,
        Some("s6".to_string()),
        Some(11),
    );
    // 迟到的旧代 VoiceStarted（epoch 5）：对快照无效（不置真）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        5,
        Some("s5".to_string()),
        Some(10),
    );
    // 当前代再一句（触发容量 2 溢出，逼消费端走快照 resync）。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "当前代句子".to_string(),
        },
        6,
        Some("s6".to_string()),
        Some(11),
    );

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    // 快照 resync：voice_active=false（旧 VoiceStarted 被宿主拒绝），
    // 身份是当前代 (6, s6, 11)。
    assert!(ui.resyncs >= 1);
    assert!(!ui.voice_active, "旧 VoiceStarted 不得经快照重开 Playing");
    assert_eq!(ui.epoch, 6);
    assert_eq!(ui.session.as_deref(), Some("s6"));
    assert_eq!(ui.turn, Some(11));
}

/// M1R3 反例二：**全新消费者 reopen**——新订阅者没有任何旧绑定可比，
/// 快照必须是它唯一且正确的恢复依据（这正是旧「消费端防回退」合同
/// 无法覆盖的场景）。
#[test]
fn stale_epoch_and_cross_talk_events_are_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    // 换代：epoch 2、会话 s2、turn 5，未在发声（身份由 UserLine 建立）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        2,
        Some("s2".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(
        (ui.epoch, ui.session.as_deref(), ui.turn),
        (2, Some("s2"), Some(5))
    );

    // 迟到的旧轮事件：旧 epoch 的 VoiceStarted（不得点亮发声）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(4),
    );
    // 同 epoch 同 turn 但别的会话（串台，不是合法换会话）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s9".to_string()),
        Some(5),
    );
    // 同 epoch 旧 turn 的别的会话（旧轮回写）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "旧轮别会话的行".to_string(),
        },
        2,
        Some("s9".to_string()),
        Some(4),
    );
    // 旧 epoch 的 VoiceEnded（不得污染 turn / epoch 绑定）。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(4),
    );
    ui.poll(&rx);

    assert!(!ui.voice_active, "旧轮 VoiceStarted 不得点亮发声");
    assert_eq!(ui.stale_ignored, 4, "四条迟到/串台事件全部被隔离");
    assert_eq!(ui.epoch, 2, "epoch 绑定不得回退");
    assert_eq!(ui.session.as_deref(), Some("s2"));
    assert_eq!(ui.turn, Some(5));
    assert_eq!(
        ui.last_user_line.as_deref(),
        Some("问"),
        "旧轮 UserLine 不得覆盖当前轮文本"
    );

    // 当前会话的正常事件照常生效。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s2".to_string()),
        Some(5),
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "当前会话事件正常生效");
    assert_eq!(ui.stale_ignored, 4);
}

/// M1R4 对齐宿主 unproven 规则：**本地已绑定 turn 而事件缺 turn**——
/// 无法证明属于当前轮：开嗓拒绝、身份不动；收口事实仍生效。这正是
/// 「NewEpoch 后缺 turn 的旧 VoiceStarted 不得重开 Playing」的消费端
/// 防线（hub 侧已拒，reducer 是纵深防御）。
#[test]
fn missing_turn_voice_started_cannot_open_when_turn_bound() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    // 绑定：epoch 2 / s2 / turn 5（turn 只能由 UserLine 建立），开嗓后收口。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "问".to_string(),
        },
        2,
        Some("s2".to_string()),
        Some(5),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s2".to_string()),
        Some(5),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        2,
        Some("s2".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(!ui.voice_active);
    assert_eq!((ui.epoch, ui.turn), (2, Some(5)));

    // 缺 turn 的 VoiceStarted（同会话）：无法证明当前轮 → 开嗓被拒。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s2".to_string()),
        None,
    );
    // 缺 turn 且异会话：串台 → 整体隔离。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s9".to_string()),
        None,
    );
    ui.poll(&rx);
    assert!(!ui.voice_active, "缺 turn 的开嗓必须被拒绝（unproven）");
    assert_eq!(ui.epoch, 2);
    assert_eq!(ui.session.as_deref(), Some("s2"), "unproven 不改写身份");
    assert_eq!(ui.turn, Some(5));
    assert_eq!(ui.stale_ignored, 2, "unproven 开嗓 + 串台各计一次拒绝");

    // 缺 turn 的收口仍生效（宁可错收口）——先由 UserLine 推进到 turn 6 再开嗓。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "下一轮".to_string(),
        },
        2,
        Some("s2".to_string()),
        Some(6),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s2".to_string()),
        Some(6),
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "新 turn（6）的开嗓照常生效");
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        2,
        Some("s2".to_string()),
        None,
    );
    ui.poll(&rx);
    assert!(!ui.voice_active, "缺 turn 的收口事实照常生效");
    assert_eq!(ui.turn, Some(6), "身份不受缺 turn 事件影响");
}

/// 溢出契约（P0 原始场景保留）：VoiceStarted 被挤掉也不得永久 Playing。
#[test]
fn fake_ui_driver_never_sticks_playing_after_overflow() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");
    // 容量 2：VoiceStarted 被 VoiceEnded 挤掉（VoiceEnded 存活但 VoiceStarted 丢失）。
    host.hub
        .publish(FrontendEventKind::VoiceStarted, 7, None, None);
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 7, None, None);
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 7, None, None); // 触发溢出

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.resyncs >= 1, "溢出必须触发 resync");
    assert!(!ui.voice_active, "快照收口：不得卡在 Playing");
    assert_eq!(ui.epoch, 7);
}
