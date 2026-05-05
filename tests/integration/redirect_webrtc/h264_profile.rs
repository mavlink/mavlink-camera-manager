use super::*;

/// Spin up MCM, wire an external H.264 UDP sender through a redirect,
/// open a WebRTC session, read the server-generated SDP offer and run
/// `assert_profile_level_id` on the `profile-level-id` observed in `a=fmtp:96`.
///
/// Shared across every H.264 profile variant so each entry point boils
/// down to "what did x264enc emit, what should the wire SDP say".
async fn run_webrtc_offer_h264_profile_check(
    profile: &str,
    producer_name: &str,
    assert_profile_level_id: impl Fn(&str, &str),
) {
    let (mcm, _client, mut sender) =
        setup_udp_redirect_with(Codec::H264, Some(profile), producer_name).await;

    let (bind, available, mut ws_sink, mut ws_stream) =
        start_webrtc_session_for_producer(&mcm.signalling_url(), producer_name, TIMEOUT)
            .await
            .unwrap_or_else(|error| {
                sender.kill().ok();
                panic!("should start WebRTC session on {profile}-profile redirect: {error}");
            });

    assert!(
        available.iter().any(|s| s.name.contains(producer_name)),
        "redirect stream should be in available streams: {available:?}"
    );

    assert_eq!(
        available
            .iter()
            .find(|s| s.name.contains(producer_name))
            .unwrap()
            .id,
        bind.producer_id,
        "bind producer_id must match the redirect stream"
    );

    let sdp_text = read_offer_sdp_text(&mut ws_stream).await;

    let fmtp_config = offer_fmtp_config(&sdp_text);

    let profile_level_id = fmtp_config
        .split(';')
        .find_map(|key_value| key_value.trim().strip_prefix("profile-level-id="))
        .unwrap_or_else(|| panic!("fmtp must carry profile-level-id, got config: {fmtp_config}"));

    assert_profile_level_id(profile_level_id, &sdp_text);

    let _ = end_webrtc_session(&mut ws_sink, &bind).await;
    sender.kill().ok();
}

/// End-to-end guard for the JM black-screen regression on H.264 Main: the
/// wire SDP offer must not be rewritten to Constrained Baseline (`42e0..`).
///
/// The gst-launch sender (`x264enc` + `profile=main`) does not emit a true
/// Main `4d..` profile-level-id on RTP (typically `42c01e`), so this test
/// asserts preservation (not forced `42e0`) rather than a specific `4d`
/// prefix. Exact `4d4029` / `640028` preservation is covered by unit tests
/// on `customize_sent_sdp`.
#[tokio::test]
async fn test_webrtc_offer_preserves_h264_main_profile() {
    run_webrtc_offer_h264_profile_check("main", "redirect_h264_main", |profile_level_id, sdp| {
        assert!(
            !profile_level_id.starts_with("42e0"),
            "expected wire profile-level-id preserved, not forced 42e0 constrained baseline, got {profile_level_id:?} in SDP:\n{sdp}",
        );
    })
    .await;
}

/// Same regression for H.264 High: offer must not be squashed to `42e0..`.
/// See `test_webrtc_offer_preserves_h264_main_profile` for why we check
/// anti-`42e0` instead of a `64..` prefix here.
#[tokio::test]
async fn test_webrtc_offer_preserves_h264_high_profile() {
    run_webrtc_offer_h264_profile_check("high", "redirect_h264_high", |profile_level_id, sdp| {
        assert!(
            !profile_level_id.starts_with("42e0"),
            "expected wire profile-level-id preserved, not forced 42e0 constrained baseline, got {profile_level_id:?} in SDP:\n{sdp}",
        );
    })
    .await;
}
