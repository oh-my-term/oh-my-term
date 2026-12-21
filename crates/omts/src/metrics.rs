use prometheus_client::encoding::text::encode_registry;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::registry::Registry;
use std::sync::OnceLock;

type LabelSet = Vec<(String, String)>;

struct ObserverMetrics {
    registry: Registry,
    inactivity_disables: Counter,
    inactivity_deletes: Counter,
    ws_disconnect_total: Counter,
    resume_total: Family<LabelSet, Counter>,
    buffer_evictions_total: Counter,
    channel_live: Gauge,
    buffer_frames: Gauge,
    buffer_bytes: Gauge,
}

static OBSERVER_METRICS: OnceLock<ObserverMetrics> = OnceLock::new();

// #208 P2P data plane: rollout/verification metrics (design record §7).
static P2P_ACTIVE_SESSIONS: OnceLock<Gauge> = OnceLock::new();
static P2P_STATE_FRAMES_TOTAL: OnceLock<Counter> = OnceLock::new();
static P2P_GRANT_DECISIONS_TOTAL: OnceLock<Family<LabelSet, Counter>> = OnceLock::new();
static P2P_CHANNELS_OPENED_TOTAL: OnceLock<Counter> = OnceLock::new();
static P2P_FALLBACKS_TOTAL: OnceLock<Family<LabelSet, Counter>> = OnceLock::new();
static P2P_NEGOTIATIONS_TOTAL: OnceLock<Counter> = OnceLock::new();
static P2P_RELAY_BYTES_TOTAL: OnceLock<Counter> = OnceLock::new();
static P2P_RELAY_BYTES_FILTERED_TOTAL: OnceLock<Counter> = OnceLock::new();
static P2P_ACK_FRAMES_TOTAL: OnceLock<Family<LabelSet, Counter>> = OnceLock::new();
static P2P_INGRESS_REJECTED_TOTAL: OnceLock<Family<LabelSet, Counter>> = OnceLock::new();
static RELAY_FRAMES_DROPPED_TOTAL: OnceLock<Family<LabelSet, Counter>> = OnceLock::new();

fn p2p_active_sessions_gauge() -> &'static Gauge {
    P2P_ACTIVE_SESSIONS.get_or_init(Gauge::default)
}

fn p2p_state_frames_counter() -> &'static Counter {
    P2P_STATE_FRAMES_TOTAL.get_or_init(Counter::default)
}

fn p2p_grant_decisions_family() -> &'static Family<LabelSet, Counter> {
    P2P_GRANT_DECISIONS_TOTAL.get_or_init(Family::default)
}

fn p2p_channels_opened_counter() -> &'static Counter {
    P2P_CHANNELS_OPENED_TOTAL.get_or_init(Counter::default)
}

fn p2p_fallbacks_family() -> &'static Family<LabelSet, Counter> {
    P2P_FALLBACKS_TOTAL.get_or_init(Family::default)
}

fn p2p_negotiations_counter() -> &'static Counter {
    P2P_NEGOTIATIONS_TOTAL.get_or_init(Counter::default)
}

fn p2p_relay_bytes_counter() -> &'static Counter {
    P2P_RELAY_BYTES_TOTAL.get_or_init(Counter::default)
}

fn p2p_relay_bytes_filtered_counter() -> &'static Counter {
    P2P_RELAY_BYTES_FILTERED_TOTAL.get_or_init(Counter::default)
}

fn p2p_ack_frames_family() -> &'static Family<LabelSet, Counter> {
    P2P_ACK_FRAMES_TOTAL.get_or_init(Family::default)
}

fn p2p_ingress_rejected_family() -> &'static Family<LabelSet, Counter> {
    P2P_INGRESS_REJECTED_TOTAL.get_or_init(Family::default)
}

fn relay_frames_dropped_family() -> &'static Family<LabelSet, Counter> {
    RELAY_FRAMES_DROPPED_TOTAL.get_or_init(Family::default)
}

/// Sessions with at least one P2P-active viewer right now. Refreshed on
/// every omtc STATE change / sweep.
pub fn set_p2p_active_sessions(count: usize) {
    p2p_active_sessions_gauge().set(count as i64);
}

/// Total TYPE_P2P_STATE frames accepted (active + fallback transitions).
pub fn observe_p2p_state_frame() {
    p2p_state_frames_counter().inc();
}

/// Grant-query outcomes by status (grant / defer / deny). Auto-renewals do
/// not count — the decision frames are the pilot-funnel denominator.
pub fn inc_p2p_grant_decision(status: &str) {
    p2p_grant_decisions_family()
        .get_or_create(&vec![("status".to_string(), status.to_string())])
        .inc();
}

/// viewer data path went relay → P2P (active STATE transition). The 30 s
/// re-assert does not increment: note_p2p_state only reports changes.
pub fn inc_p2p_channel_opened() {
    p2p_channels_opened_counter().inc();
}

/// viewer data path fell back to the relay, by cause (omtc_fallback /
/// stale_state / revoke / conn_close).
pub fn inc_p2p_fallback(cause: &str) {
    p2p_fallbacks_family()
        .get_or_create(&vec![("cause".to_string(), cause.to_string())])
        .inc();
}

/// First forwarding of a fresh SIGNAL attempt (the negotiation funnel's
/// numerator; duplicate SIGNALs for a known attempt do not count).
pub fn inc_p2p_negotiation() {
    p2p_negotiations_counter().inc();
}

/// kv>0 BROADCAST-downlink bytes omts pushed into browser conn send queues
/// (`send_to_browser` only — directed SIGNAL replies and observer replay
/// are not counted). Replay traffic counts; this measures relayed viewer
/// delivery volume, not wire volume.
pub fn inc_p2p_relay_bytes(bytes: usize) {
    p2p_relay_bytes_counter().inc_by(to_i64(bytes) as u64);
}

/// kv>0 broadcast-downlink bytes NOT relayed because the target conn was
/// P2P-active — the offload saving this feature exists for.
pub fn inc_p2p_relay_bytes_filtered(bytes: usize) {
    p2p_relay_bytes_filtered_counter().inc_by(to_i64(bytes) as u64);
}

/// TYPE_P2P_ACK frames by `direction` (which stream the watermark
/// describes: "downlink" = viewer acking omtc's sender-0 stream,
/// "uplink" = omtc acking a viewer's stream) and `result`
/// (forwarded / dropped_shape / dropped_unattributed / dropped_not_owner).
pub fn observe_p2p_ack_frame(direction: &str, result: &str) {
    p2p_ack_frames_family()
        .get_or_create(&vec![
            ("direction".to_string(), direction.to_string()),
            ("result".to_string(), result.to_string()),
        ])
        .inc();
}

/// P2P control frames refused at ingress by frame `kind`
/// ("state" / "lease_check") and refusal `reason`.
pub fn inc_p2p_ingress_rejected(kind: &str, reason: &str) {
    p2p_ingress_rejected_family()
        .get_or_create(&vec![
            ("kind".to_string(), kind.to_string()),
            ("reason".to_string(), reason.to_string()),
        ])
        .inc();
}

/// Frames the relay dropped by the direction x type policy (issue #16
/// W2-01), by `direction` ("browser_to_device" / "device_to_browser") and
/// fixed-enum `reason` ("frame_type" / "sid_mismatch" / "plaintext" /
/// "undecodable" — a frame whose header cannot be parsed, dropped instead
/// of forwarded since issue #16 W2-01's follow-up). No session / device
/// label — same cardinality rule as the observer metrics.
pub fn inc_relay_frame_dropped(direction: &str, reason: &str) {
    relay_frames_dropped_family()
        .get_or_create(&vec![
            ("direction".to_string(), direction.to_string()),
            ("reason".to_string(), reason.to_string()),
        ])
        .inc();
}

fn observer_metrics() -> &'static ObserverMetrics {
    OBSERVER_METRICS.get_or_init(|| {
        let mut registry = Registry::default();

        let ws_disconnect_total = Counter::default();
        let resume_total = Family::<LabelSet, Counter>::default();
        let buffer_evictions_total = Counter::default();
        let channel_live = Gauge::default();
        let buffer_frames = Gauge::default();
        let buffer_bytes = Gauge::default();

        // #208/#210: P2P rollout metrics ride the same rendered registry.
        // Counters are registered with their BASE name: prometheus-client
        // appends `_total` at encode time (r3 #13 — registering a
        // pre-suffixed name used to render `_total_total` samples).
        registry.register(
            "omt_p2p_active_sessions",
            "Sessions with at least one P2P-active viewer right now",
            p2p_active_sessions_gauge().clone(),
        );
        registry.register(
            "omt_p2p_state_frames",
            "TYPE_P2P_STATE frames accepted from omtc",
            p2p_state_frames_counter().clone(),
        );
        registry.register(
            "omt_p2p_grant_decisions",
            "TYPE_P2P_GRANT query outcomes by status",
            p2p_grant_decisions_family().clone(),
        );
        registry.register(
            "omt_p2p_channels_opened",
            "Viewer data paths that switched to the direct channel",
            p2p_channels_opened_counter().clone(),
        );
        registry.register(
            "omt_p2p_fallbacks",
            "Viewer data paths that fell back to the relay, by cause",
            p2p_fallbacks_family().clone(),
        );
        registry.register(
            "omt_p2p_negotiations",
            "Fresh P2P SIGNAL attempts forwarded to omtc",
            p2p_negotiations_counter().clone(),
        );
        registry.register(
            "omt_p2p_relay_bytes",
            "kv>0 broadcast-downlink bytes pushed into browser conn send queues",
            p2p_relay_bytes_counter().clone(),
        );
        registry.register(
            "omt_p2p_relay_bytes_filtered",
            "kv>0 broadcast-downlink bytes not relayed because the conn was P2P-active",
            p2p_relay_bytes_filtered_counter().clone(),
        );
        registry.register(
            "omt_p2p_ack_frames",
            "TYPE_P2P_ACK frames by stream direction and outcome",
            p2p_ack_frames_family().clone(),
        );
        registry.register(
            "omt_p2p_ingress_rejected",
            "P2P control frames refused at ingress by kind and reason",
            p2p_ingress_rejected_family().clone(),
        );
        registry.register(
            "omt_relay_frames_dropped",
            "Relay frames dropped by the direction x type policy (issue #16 W2-01)",
            relay_frames_dropped_family().clone(),
        );

        let inactivity_disables = Counter::default();
        let inactivity_deletes = Counter::default();
        registry.register("omt_inactivity_disables", "Accounts auto-disabled for inactivity", inactivity_disables.clone());
        registry.register("omt_inactivity_deletes", "Unrecovered inactive accounts deleted", inactivity_deletes.clone());

        registry.register(
            "omt_observer_ws_disconnect",
            "Observer WebSocket disconnects",
            ws_disconnect_total.clone(),
        );
        registry.register(
            "omt_observer_resume",
            "Observer resume outcomes by result",
            resume_total.clone(),
        );
        registry.register(
            "omt_observer_buffer_evictions",
            "Observer replay buffer evictions",
            buffer_evictions_total.clone(),
        );
        registry.register(
            "omt_observer_channel_live",
            "Live observer channels currently attached",
            channel_live.clone(),
        );
        registry.register(
            "omt_observer_buffer_frames",
            "Buffered observer replay frames currently retained",
            buffer_frames.clone(),
        );
        registry.register(
            "omt_observer_buffer_bytes",
            "Buffered observer replay bytes currently retained",
            buffer_bytes.clone(),
        );

        ObserverMetrics {
            registry,
            ws_disconnect_total,
            resume_total,
            buffer_evictions_total,
            channel_live,
            buffer_frames,
            buffer_bytes,
            inactivity_disables,
            inactivity_deletes,
        }
    })
}

// Audit L (2026-09-18) / release#2 follow-up: the observer metrics carry
// NO per-session or per-device dimension. session_id mints a fresh label
// per session; on open-registration instances (public-us) device_id is
// equally unbounded — either one is a cardinality bomb and a data leak.
// The only label left is the low-enum resume `result`; per-device /
// per-session diagnosis lives in the tracing logs, not in metrics.
fn result_labels(result: &str) -> LabelSet {
    vec![("result".to_string(), result.to_string())]
}

fn to_i64(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

pub fn inc_inactivity_disables(count: usize) {
    observer_metrics().inactivity_disables.inc_by(count as u64);
}

pub fn inc_inactivity_deletes() {
    observer_metrics().inactivity_deletes.inc();
}

pub fn observe_ws_disconnect() {
    observer_metrics().ws_disconnect_total.inc();
}

pub fn observe_resume(result: &str) {
    observer_metrics()
        .resume_total
        .get_or_create(&result_labels(result))
        .inc();
}

pub fn observe_buffer_evictions(evictions: usize) {
    if evictions == 0 {
        return;
    }
    observer_metrics()
        .buffer_evictions_total
        .inc_by(evictions as u64);
}

/// Publish the server-wide observer state. The hub sums every live
/// session before calling (release#2), so concurrent sessions add up
/// instead of racing to overwrite each other's samples.
pub fn set_session_state(live_channels: usize, frames: usize, bytes: usize) {
    observer_metrics().channel_live.set(to_i64(live_channels));
    observer_metrics().buffer_frames.set(to_i64(frames));
    observer_metrics().buffer_bytes.set(to_i64(bytes));
}

pub fn render() -> String {
    let metrics = observer_metrics();
    let mut out = String::new();
    encode_registry(&mut out, &metrics.registry).expect("encode prometheus metrics");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_contains_observer_metrics() {
        observe_ws_disconnect();
        observe_resume("replay");
        observe_buffer_evictions(2);
        set_session_state(3, 5, 7);

        let rendered = render();
        assert!(rendered.contains("\nomt_observer_ws_disconnect_total "));
        assert!(rendered.contains("result=\"replay\""));
        assert!(rendered.contains("omt_observer_buffer_frames"));
        assert!(rendered.contains("omt_observer_buffer_bytes"));
    }

    /// Audit L / release#2 (+ follow-up): neither session_id nor device_id
    /// may ever appear as a label — both are unbounded cardinality on
    /// open-registration instances, and both leak identifiers to whoever
    /// is allowed to scrape.
    #[test]
    fn render_never_contains_session_or_device_labels() {
        observe_ws_disconnect();
        observe_resume("replay");
        observe_buffer_evictions(1);
        set_session_state(1, 1, 1);
        let rendered = render();
        assert!(!rendered.contains("session_id="));
        assert!(!rendered.contains("device_id="));
    }

    /// r3 #13: counters render with exactly ONE `_total` suffix — samples
    /// are matchable by the names the design record (§7) documents, and no
    /// `_total_total` double suffix ever appears.
    #[test]
    fn p2p_counter_samples_render_with_single_total_suffix() {
        set_p2p_active_sessions(2);
        observe_p2p_state_frame();
        inc_p2p_grant_decision("grant");
        inc_p2p_grant_decision("defer");
        inc_p2p_channel_opened();
        inc_p2p_fallback("omtc_fallback");
        inc_p2p_negotiation();
        inc_p2p_relay_bytes(11);
        inc_p2p_relay_bytes_filtered(7);
        observe_p2p_ack_frame("downlink", "forwarded");
        observe_p2p_ack_frame("uplink", "forwarded");
        observe_p2p_ack_frame("downlink", "dropped_unattributed");
        inc_p2p_ingress_rejected("state", "superseded_transport");
        inc_p2p_ingress_rejected("lease_check", "superseded_transport");
        inc_relay_frame_dropped("browser_to_device", "frame_type");

        let rendered = render();
        assert!(rendered.contains(
            "\nomt_relay_frames_dropped_total{direction=\"browser_to_device\",reason=\"frame_type\"} "
        ));
        for name in [
            "omt_p2p_state_frames_total",
            "omt_p2p_channels_opened_total",
            "omt_p2p_negotiations_total",
            "omt_p2p_relay_bytes_total",
            "omt_p2p_relay_bytes_filtered_total",
        ] {
            assert!(
                rendered.contains(&format!("\n{name} ")),
                "expected an exact sample line for {name} in:\n{rendered}"
            );
        }
        // Family samples carry their label and the single suffix.
        assert!(rendered.contains("\nomt_p2p_grant_decisions_total{status=\"grant\"} "));
        assert!(rendered.contains("\nomt_p2p_grant_decisions_total{status=\"defer\"} "));
        assert!(rendered.contains("\nomt_p2p_fallbacks_total{cause=\"omtc_fallback\"} "));
        assert!(rendered
            .contains("\nomt_p2p_ack_frames_total{direction=\"downlink\",result=\"forwarded\"} "));
        assert!(rendered
            .contains("\nomt_p2p_ack_frames_total{direction=\"uplink\",result=\"forwarded\"} "));
        assert!(rendered.contains(
            "\nomt_p2p_ack_frames_total{direction=\"downlink\",result=\"dropped_unattributed\"} "
        ));
        assert!(rendered.contains(
            "\nomt_p2p_ingress_rejected_total{kind=\"state\",reason=\"superseded_transport\"} "
        ));
        assert!(rendered.contains(
            "\nomt_p2p_ingress_rejected_total{kind=\"lease_check\",reason=\"superseded_transport\"} "
        ));
        assert!(rendered.contains("\nomt_p2p_active_sessions 2"));
        assert!(
            !rendered.contains("_total_total"),
            "double suffix must never render:\n{rendered}"
        );
    }
}
