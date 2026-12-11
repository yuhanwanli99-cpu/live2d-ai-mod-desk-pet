use super::*;

// ------------------------------------------------------------------ 测试

/// 默认 `ModServices`（无宿主注入）必须**全能力不可用**——
/// 「Mod 能察觉 host_capability_unavailable」是 P2 start 检查的地基。
#[test]
fn default_services_report_every_frontend_capability_unavailable() {
    let s = ModServices::new(
        live2d_ai_mod_system::ModActionSender::new(|_| false),
        live2d_ai_mod_system::SaySender::new(|_| true),
        live2d_ai_mod_system::ModEventSender::new(|_, _| true),
        live2d_ai_mod_system::ModLogger::new(|_, _| {}),
    );
    assert!(!s.readiness.enabled());
    assert!(!s.frontend_events.enabled());
    assert!(!s.playback.enabled());
    assert!(!s.speech.enabled());
    assert!(!s.model_catalog.enabled());
    assert!(!s.own_config.enabled());
    assert!(!s.app_launcher.enabled());
    // 缺失语义如实：订阅不到、读数静音、识别 Unconfigured、URL None。
    assert!(s.frontend_events.subscribe(8).is_none());
    assert_eq!(s.playback.read().mouth_level, None);
    assert_eq!(
        s.speech
            .recognize(SpeechRequest {
                audio: vec![1],
                audio_kind: SpeechAudio::Wav,
            })
            .err(),
        Some(SpeechError::Unconfigured)
    );
    assert_eq!(s.app_launcher.open(), None);
    assert_eq!(s.own_config.submit(serde_json::json!({"skin": "x"})), None);
}

/// 全能力接线 + **每个探针可控**（M1R2：不再有固定答案）。
#[test]
fn fake_host_wires_and_controls_every_capability() {
    let (services, host) = FakeHost::services();
    assert!(services.readiness.enabled());
    assert!(services.frontend_events.enabled());
    assert!(services.playback.enabled());
    assert!(services.speech.enabled());
    assert!(services.model_catalog.enabled());
    assert!(services.own_config.enabled());
    assert!(services.app_launcher.enabled());

    // readiness：bind（假）后 UI 线程立刻拿到端口。
    host.readiness_signal.publish(18080);
    assert_eq!(
        services.readiness.wait_ready(Duration::from_millis(50)),
        Some(live2d_ai_mod_system::HostReady { port: 18080 })
    );

    // playback 探针：默认读数 + 覆盖（cpal 故障降级）。
    assert_eq!(
        services.playback.read(),
        PlaybackReading {
            playback_active: true,
            mouth_level: Some(0.5),
        }
    );
    host.set_playback(PlaybackReading {
        playback_active: false,
        mouth_level: None,
    });
    assert_eq!(
        services.playback.read(),
        PlaybackReading {
            playback_active: false,
            mouth_level: None,
        },
        "cpal 故障降级读数必须如实可控"
    );

    // ASR 探针：默认成功 + 覆盖错误。
    assert_eq!(
        services
            .speech
            .recognize(SpeechRequest {
                audio: b"RIFF".to_vec(),
                audio_kind: SpeechAudio::Wav,
            })
            .as_deref(),
        Ok("假识别结果")
    );
    host.set_asr(Err(SpeechError::Unconfigured));
    assert_eq!(
        services
            .speech
            .recognize(SpeechRequest {
                audio: b"RIFF".to_vec(),
                audio_kind: SpeechAudio::Wav,
            })
            .err(),
        Some(SpeechError::Unconfigured)
    );

    // say 探针：调用被记录 + 返回值可控。
    assert!(services.say_tx.say("宠物窗第一句"));
    host.set_say_ok(false);
    assert!(!services.say_tx.say("第二句被拒"));
    assert_eq!(
        *host.say_calls.lock().unwrap(),
        vec!["宠物窗第一句".to_string(), "第二句被拒".to_string()]
    );

    // catalog 探针：默认 None（宿主没扫到），设值后如实返回。
    assert_eq!(services.model_catalog.catalog(), None);
    let cat = ModelCatalog {
        root: std::path::PathBuf::from("/fake/models"),
        builtin_rel_path: "bai/runtime/bai.model3.json".to_string(),
        entries: vec![ModelCatalogEntry {
            name: "bai".to_string(),
            rel_path: "bai/runtime/bai.model3.json".to_string(),
        }],
    };
    host.set_catalog(Some(cat.clone()));
    assert_eq!(services.model_catalog.catalog(), Some(cat));

    // launcher 探针：None（端口未就绪）→ URL。
    assert_eq!(services.app_launcher.open(), None);
    host.set_launcher_url(Some("http://127.0.0.1:18080/app/".to_string()));
    assert_eq!(
        services.app_launcher.open(),
        Some("http://127.0.0.1:18080/app/".to_string())
    );
}

/// Own config 的「已入队 ≠ 已落盘」语义（M1R2）：
/// submit 拿到提交序号、pending 增加，但 confirmed **不**推进；测试显式
/// persist_one（扮演后台 writer）后才确认；失败则记 last_error（序号不回收，
/// `confirmed_version` 保持最近一次成功）。
#[test]
fn own_config_submit_is_queued_not_persisted_until_writer_confirms() {
    let (services, host) = FakeHost::services();

    let seq1 = services
        .own_config
        .submit(serde_json::json!({"skin": "a/b.model3.json"}))
        .expect("入队成功");
    assert_eq!(seq1, 1, "提交序号从 1 起");
    // M1R3 单在飞：上一笔未落定时新提交必须被拒（None，不分配序号）。
    assert_eq!(
        services
            .own_config
            .submit(serde_json::json!({"opacity": 0.9})),
        None,
        "单在飞：pending=1 时新提交拒绝"
    );
    let st = services.own_config.status();
    assert_eq!(st.pending, 1, "已入队（且只有一笔）");
    assert_eq!(st.confirmed_version, 0, "尚未落盘：confirmed 不得推进");
    assert_eq!(st.last_error, None);

    // UI 若此刻把 confirmed 当「已保存」就是错的——先落盘第一笔。
    host.own_config.lock().unwrap().persist_one(true);
    let st = services.own_config.status();
    assert_eq!(st.pending, 0);
    assert_eq!(st.confirmed_version, seq1, "确认的是提交序号（相等判定）");

    // 第二笔提交后**失败**：last_error 可见，confirmed_version 保持上一笔成功值。
    let seq2 = services
        .own_config
        .submit(serde_json::json!({"opacity": 0.7}))
        .expect("入队成功");
    assert_eq!(seq2, 2);
    host.own_config.lock().unwrap().persist_one(false);
    let st = services.own_config.status();
    assert_eq!(st.pending, 0);
    assert_eq!(st.confirmed_version, seq1, "失败笔不推进确认");
    assert!(st.last_error.is_some(), "失败原因必须可见");

    // 第三笔成功：confirmed_version = 3（最近一次成功；#2 的失败看 last_error/账本）。
    let seq3 = services
        .own_config
        .submit(serde_json::json!({"hit": "through"}))
        .expect("入队成功");
    assert_eq!(seq3, 3);
    host.own_config.lock().unwrap().persist_one(true);
    let st = services.own_config.status();
    assert_eq!(st.confirmed_version, 3);
    assert_eq!(st.last_error, None, "最近一次成功清掉错误");
    // 提交日志带序号，顺序完整。
    let log = host.own_config.lock().unwrap();
    assert_eq!(
        log.log.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}
