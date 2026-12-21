//! 中继的「方向 × 类型」名单（issue #16 W2-01）。
//!
//! omtc 把设备 WS 上收到的每一帧都当成 omts 发的（`decode_server_control(..,
//! ServerToClient)` 除了 reconcile 之外不约束方向），omta 也把一批类型当
//! 「服务端控制帧」跳过解密直接信任。中继原先只按会话归属路由、不看类型，
//! 于是持有效 JWT 的浏览器能让自己的设备执行 omts 专有的明文控制帧
//! （handoff / reconnect_hint / takeover_complete / 任意会话的 kill），设备也能
//! 把 omts 专有的控制帧伪造给自己的浏览器。
//!
//! - 浏览器 → 设备：白名单，默认拒绝。proto 新增类型漏配时是拒绝。
//! - 设备 → omts：黑名单，只列设备不该发的类型。设备合法发送的类型多，还有
//!   枚举外的旧值（33 = 已退役的首装引导认证应答，omta 仍兼容），白名单容易
//!   误伤。
//!
//! 两个 `match` 都不带兜底分支：proto 新增类型时这里编译不过，必须先归类。
//! 名单出处：`proto/omt_v3.proto` 每个类型旁的方向注释，加上全仓的发送点
//! （omta `web/src/js` 的 `_sendFrame` / `ws.send`、omtc / omtc-lib 的线上帧
//! 构造、omts 自己的 `encode_server_msg`）。改动名单时同步改下面测试里的清单。

use super::*;
use std::sync::Mutex;

/// 丢弃日志的节流窗口：每个方向每 60 秒最多一条 warn。
const DROP_LOG_INTERVAL: Duration = Duration::from_secs(60);

/// 中继的两个方向（丢弃日志与 metrics 的标签）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelayDirection {
    BrowserToDevice,
    DeviceToBrowser,
}

impl RelayDirection {
    fn label(self) -> &'static str {
        match self {
            Self::BrowserToDevice => "browser_to_device",
            Self::DeviceToBrowser => "device_to_browser",
        }
    }
}

/// 浏览器帧被拒的原因（metrics 标签，取值固定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DropReason {
    /// 类型不在该方向的名单里（含枚举外的类型号）。
    FrameType,
    /// 浏览器帧的 header.sid 不是这条连接自己的会话（known #1）。
    SidMismatch,
    /// 浏览器发的端到端数据帧没有加密。
    Plaintext,
    /// 帧头解不出来（截断、损坏或不是本协议的帧）。设备离线时照旧先回
    /// offline，在线时丢弃——以前会原样转发（codex relay-p3 的后续项）。
    Undecodable,
}

impl DropReason {
    fn label(self) -> &'static str {
        match self {
            Self::FrameType => "frame_type",
            Self::SidMismatch => "sid_mismatch",
            Self::Plaintext => "plaintext",
            Self::Undecodable => "undecodable",
        }
    }
}

/// 浏览器帧经名单判定后的去向。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserFrameUse {
    /// 端到端数据帧，原样转发给设备，必须 `kv > 0`。omtc 的解码入口本来就
    /// 拒收明文 Data 帧，中继早拒只是为了不让这类帧消耗设备的 ingress
    /// 断路器额度（known #1 的附带建议）。
    ForwardEncrypted,
    /// 经专门分支转发的端到端数据帧（RESIZE / FILES_CWD；协议里 FILES_CWD
    /// 属 Class A、RESIZE 属 Data，都受「Data 帧不得明文」约束），与上一条
    /// 一样必须 `kv > 0`：omtc 的解码入口同样拒收它们的明文版本，中继
    /// 转发过去只会让这类帧白占设备的 ingress 断路器额度（codex relay-p3）。
    ForwardEncryptedArm,
    /// 明文的会话关闭。只能关这条 WS 自己的会话：omtc 收到 kill 会直接
    /// 结束该会话的 PTY，并清掉它的 last-page 缓存。
    KillOwnSession,
    /// `handle_browser_message_for_conn` 里有专门分支，各自校验后转发。
    ForwardViaArm,
    /// 在 omts 终止（浏览器 ↔ omts 的帧，或专门分支直接拒绝的帧），不会
    /// 下发设备，所以这里不约束。
    TerminatesAtOmts,
    /// 默认拒绝。
    Deny,
}

/// 日志里用的类型名：枚举内是变体名，枚举外是原始数值（分发处把认不出的
/// 类型号回落成 Input / Output，不能照抄）。
pub(crate) fn type_label(raw: i32) -> String {
    match MsgType::try_from(raw) {
        Ok(t) => format!("{t:?}"),
        Err(_) => format!("type#{raw}"),
    }
}

/// 浏览器 → 设备的类型名单。
pub(crate) fn browser_to_device(t: MsgType) -> BrowserFrameUse {
    use BrowserFrameUse::*;
    use MsgType::*;
    match t {
        // 默认分支原样转发的端到端数据帧。KEY_REQ / CLAIM_ACK / HEARTBEAT /
        // TOFU_CHALLENGE 当前 omta 没有发送点，proto 标注 browser → omtc，
        // 留给旧页面。
        TypeInput
        | TypeCreate
        | TypeRefresh
        | TypeFileOp
        | TypeKeyReq
        | TypeClaimAck
        | TypeHeartbeat
        | TypeTofuChallenge
        | TypeFileUploadChunk
        | TypeFileDownloadStart
        | TypeFileTransferCancel => ForwardEncrypted,
        TypeKill => KillOwnSession,
        TypeResize | TypeFilesCwd => ForwardEncryptedArm,
        TypeAuth | TypeRekey | TypeP2pSignal | TypeP2pAck => ForwardViaArm,
        TypeP2pGrant
        | TypeSignedMetaQuery
        | TypeObserverHello
        | TypeObserverAck
        | TypeRelayProbe => TerminatesAtOmts,
        TypeReconcile | TypeP2pState => TerminatesAtOmts,
        // 其余一概不发往设备：omtc → browser 的帧、omts 专有的控制帧、
        // 设备 → omts 的帧、浏览器 ↔ omts 的帧。
        TypeOutput
        | TypeStatus
        | TypeSessionKey
        | TypeSnapshot
        | TypeSnapshotV2
        | TypeSnapshotBegin
        | TypeClaim
        | TypeClaimPrompt
        | TypeHandoff
        | TypeTakeoverComplete
        | TypeClientDisconnected
        | TypeDeviceReconnected
        | TypeError
        | TypeSignedMetaPut
        | TypeSignedMetaPutAck
        | TypeSignedMetaQueryReply
        | TypeSignedMetaDigest
        | TypeTofuCode
        | TypeDeviceRenameRequest
        | TypeDeviceRenameAck
        | TypeSessionRenameRequest
        | TypeSessionRenameAck
        | TypeCreateAck
        | TypeFileUploadChunkResp
        | TypeFileDownloadStartResp
        | TypeFileDownloadChunk
        | TypeAuthorizePubkeyRequest
        | TypeAuthorizePubkeyAck
        | TypeObserverHelloAck
        | TypeObserverReplayDone
        | TypeListSessions
        | TypeListSessionsReply
        | TypeViewerStatus
        | TypeViewerSnapshotBegin
        | TypeViewerP2pAck
        | TypeMoved
        | TypeReconnectHint => Deny,
    }
}

/// 浏览器帧能不能继续往下走。`raw_type` 是 `Header.type` 的原值：枚举外的
/// 类型号（已退役的 32 / 33、未来才有的值）一律拒绝，不能像 `msg_type` 那样
/// 回落成 Input。
pub(crate) fn admit_browser_frame(
    raw_type: i32,
    header: &omt_common::proto::Header,
    session_id: &str,
) -> Result<(), DropReason> {
    use BrowserFrameUse::*;
    let verdict = match MsgType::try_from(raw_type) {
        Ok(t) => browser_to_device(t),
        Err(_) => return Err(DropReason::FrameType),
    };
    // 帧只会送到「连接会话」所属的设备。帧头写别的会话 id，设备会按那个会话
    // 的密钥解密、往那个会话上套用（known #1：残留 .partial 文件）。omta 的
    // 发送点一律用连接自己的会话 id。
    if verdict != TerminatesAtOmts && header.sid != session_id {
        return Err(DropReason::SidMismatch);
    }
    match verdict {
        ForwardEncrypted | ForwardEncryptedArm if header.kv == 0 => Err(DropReason::Plaintext),
        ForwardEncrypted | ForwardEncryptedArm | KillOwnSession | ForwardViaArm | TerminatesAtOmts => Ok(()),
        Deny => Err(DropReason::FrameType),
    }
}

/// 设备 → omts 的类型黑名单：false = 设备不该发的类型，丢弃。
///
/// 名单里每一项都是 omts 专有的控制帧（transport / 多节点 / P2P 授权 /
/// rename·authorize 请求 / signed-meta 应答），或只该由浏览器发的
/// TOFU_CHALLENGE；全仓 omtc / omtc-lib 没有它们的构造点，只有接收处理。
/// SNAPSHOT_BEGIN 的 proto 注释写的也是 server → browser，但 omtc 自己会发
/// （旧版快照，`omtc/src/cmd_terminal.rs`），所以不在名单里。
pub(crate) fn device_may_send(t: MsgType) -> bool {
    use MsgType::*;
    match t {
        TypeHandoff
        | TypeTakeoverComplete
        | TypeClientDisconnected
        | TypeDeviceReconnected
        | TypeMoved
        | TypeReconnectHint
        | TypeP2pGrant
        | TypeRelayProbe
        | TypeSignedMetaPutAck
        | TypeSignedMetaQueryReply
        | TypeDeviceRenameRequest
        | TypeSessionRenameRequest
        | TypeAuthorizePubkeyRequest
        | TypeTofuChallenge
        | TypeListSessions
        | TypeListSessionsReply
        | TypeViewerStatus
        | TypeViewerSnapshotBegin
        | TypeViewerP2pAck => false,
        // 其余类型设备可以发。这不等于一定转发给浏览器：归属门禁与
        // Status / Claim / Reconcile 等专门分支照旧各管各的。
        TypeOutput
        | TypeInput
        | TypeStatus
        | TypeCreate
        | TypeResize
        | TypeRefresh
        | TypeFileOp
        | TypeAuth
        | TypeKeyReq
        | TypeSessionKey
        | TypeRekey
        | TypeSnapshot
        | TypeClaim
        | TypeReconcile
        | TypeSnapshotBegin
        | TypeFilesCwd
        | TypeKill
        | TypeError
        | TypeClaimPrompt
        | TypeClaimAck
        | TypeHeartbeat
        | TypeSignedMetaPut
        | TypeSignedMetaQuery
        | TypeSignedMetaDigest
        | TypeTofuCode
        | TypeDeviceRenameAck
        | TypeSessionRenameAck
        | TypeFileUploadChunk
        | TypeFileUploadChunkResp
        | TypeFileDownloadStart
        | TypeFileDownloadStartResp
        | TypeFileDownloadChunk
        | TypeFileTransferCancel
        | TypeAuthorizePubkeyAck
        | TypeObserverHello
        | TypeObserverHelloAck
        | TypeObserverAck
        | TypeObserverReplayDone
        | TypeP2pSignal
        | TypeP2pAck
        | TypeP2pState
        | TypeCreateAck
        | TypeSnapshotV2 => true,
    }
}

/// 丢弃日志的节流闸：窗口内只放行第一条，其余只计数。
#[derive(Default)]
struct DropLogGate {
    last_emit: Option<Instant>,
    suppressed: u64,
}

impl DropLogGate {
    const fn new() -> Self {
        Self {
            last_emit: None,
            suppressed: 0,
        }
    }

    /// 这一帧要不要打 warn。放行时带上上一个窗口压掉的条数。
    fn admit(&mut self, now: Instant) -> Option<u64> {
        match self.last_emit {
            Some(at) if now.saturating_duration_since(at) < DROP_LOG_INTERVAL => {
                self.suppressed += 1;
                None
            }
            _ => {
                let suppressed = std::mem::take(&mut self.suppressed);
                self.last_emit = Some(now);
                Some(suppressed)
            }
        }
    }
}

static BROWSER_TO_DEVICE_LOG: Mutex<DropLogGate> = Mutex::new(DropLogGate::new());
static DEVICE_TO_BROWSER_LOG: Mutex<DropLogGate> = Mutex::new(DropLogGate::new());

/// 丢弃一帧时调用：计数进 metrics，日志按方向节流。被拒的帧可能是攻击
/// 流量，逐帧打日志就成了日志放大器。
pub(crate) fn note_dropped_frame(
    direction: RelayDirection,
    reason: DropReason,
    detail: std::fmt::Arguments<'_>,
) {
    crate::metrics::inc_relay_frame_dropped(direction.label(), reason.label());
    let gate = match direction {
        RelayDirection::BrowserToDevice => &BROWSER_TO_DEVICE_LOG,
        RelayDirection::DeviceToBrowser => &DEVICE_TO_BROWSER_LOG,
    };
    let emit = gate
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .admit(Instant::now());
    match emit {
        Some(suppressed) => tracing::warn!(
            "relay dropped frame ({} {}, {suppressed} more suppressed since the previous line): {}",
            direction.label(),
            reason.label(),
            detail
        ),
        None => tracing::debug!(
            "relay dropped frame ({} {}): {}",
            direction.label(),
            reason.label(),
            detail
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws_relay::test_support::*;
    use omt_common::proto::{encode_frame, Header};

    /// `proto/omt_v3.proto` 里的全部 `TYPE_X = N`（名，值）。omt-common 的
    /// build.rs 编译的就是这个文件，所以这里读到的就是枚举的来源，不靠手抄。
    fn proto_msg_types() -> Vec<(&'static str, i32)> {
        const PROTO: &str = include_str!("../../../../proto/omt_v3.proto");
        PROTO
            .lines()
            .filter_map(|line| {
                let line = line.trim_start();
                if !line.starts_with("TYPE_") {
                    return None;
                }
                let (name, rest) = line.split_once('=')?;
                let value: i32 = rest
                    .trim_start()
                    .chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse()
                    .ok()?;
                Some((name.trim_end(), value))
            })
            .collect()
    }

    /// proto 里当前最大的类型号。枚举外的探测值从它往后取。
    fn max_proto_type_value() -> i32 {
        proto_msg_types().iter().map(|(_, v)| *v).max().unwrap()
    }

    /// 浏览器 → 设备：`kv > 0` 时会原样转发到设备的全部类型。
    fn browser_forwarded_encrypted() -> Vec<MsgType> {
        use MsgType::*;
        vec![
            // 默认分支转发的端到端数据帧
            TypeInput,
            TypeCreate,
            TypeRefresh,
            TypeFileOp,
            TypeKeyReq,
            TypeClaimAck,
            TypeHeartbeat,
            TypeTofuChallenge,
            TypeFileUploadChunk,
            TypeFileDownloadStart,
            TypeFileTransferCancel,
            // 有专门分支、各自校验后转发
            TypeResize,
            TypeFilesCwd,
            TypeAuth,
            TypeRekey,
            // 明文，只关自己的会话
            TypeKill,
        ]
    }

    /// 浏览器 → 设备：`kv = 0`（明文）也会转发的全部类型。
    fn browser_forwarded_plaintext() -> Vec<MsgType> {
        use MsgType::*;
        vec![TypeAuth, TypeRekey, TypeKill]
    }

    /// 浏览器 → 设备：经专门分支转发、但同样必须 `kv > 0` 的端到端数据帧
    /// （Class A：omtc 的解码入口拒收它们的明文版本，中继在入口早拒）。
    fn browser_forwarded_encrypted_arm() -> Vec<MsgType> {
        use MsgType::*;
        vec![TypeResize, TypeFilesCwd]
    }

    /// 浏览器 → 设备：任何情况下都不下发设备的全部类型（与上面第一个清单
    /// 合起来正好是 proto 的全部类型）。
    fn browser_never_forwarded() -> Vec<MsgType> {
        use MsgType::*;
        vec![
            TypeOutput,
            TypeStatus,
            TypeSessionKey,
            TypeSnapshot,
            TypeSnapshotV2,
            TypeSnapshotBegin,
            TypeClaim,
            TypeReconcile,
            TypeClaimPrompt,
            TypeHandoff,
            TypeTakeoverComplete,
            TypeClientDisconnected,
            TypeDeviceReconnected,
            TypeError,
            TypeSignedMetaPut,
            TypeSignedMetaPutAck,
            TypeSignedMetaQuery,
            TypeSignedMetaQueryReply,
            TypeSignedMetaDigest,
            TypeTofuCode,
            TypeDeviceRenameRequest,
            TypeDeviceRenameAck,
            TypeSessionRenameRequest,
            TypeSessionRenameAck,
            TypeCreateAck,
            TypeFileUploadChunkResp,
            TypeFileDownloadStartResp,
            TypeFileDownloadChunk,
            TypeAuthorizePubkeyRequest,
            TypeAuthorizePubkeyAck,
            TypeObserverHello,
            TypeObserverHelloAck,
            TypeObserverAck,
            TypeObserverReplayDone,
            TypeMoved,
            TypeReconnectHint,
            TypeP2pGrant,
            TypeRelayProbe,
            TypeP2pSignal,
            TypeP2pAck,
            TypeP2pState,
            TypeListSessions,
            TypeListSessionsReply,
            TypeViewerStatus,
            TypeViewerSnapshotBegin,
            TypeViewerP2pAck,
        ]
    }

    /// 设备 → omts：设备不该发的全部类型。
    fn device_never_sends() -> Vec<MsgType> {
        use MsgType::*;
        vec![
            TypeHandoff,
            TypeTakeoverComplete,
            TypeClientDisconnected,
            TypeDeviceReconnected,
            TypeMoved,
            TypeReconnectHint,
            TypeP2pGrant,
            TypeRelayProbe,
            TypeSignedMetaPutAck,
            TypeSignedMetaQueryReply,
            TypeDeviceRenameRequest,
            TypeSessionRenameRequest,
            TypeAuthorizePubkeyRequest,
            TypeTofuChallenge,
            TypeListSessions,
            TypeListSessionsReply,
            TypeViewerStatus,
            TypeViewerSnapshotBegin,
            TypeViewerP2pAck,
        ]
    }

    fn type_label(raw: i32) -> String {
        super::type_label(raw)
    }

    /// proto 里的每一个类型在两个方向上都必须被显式归类。proto 加了类型时
    /// 两个 `match` 先编译不过；归类了却没写进这里的清单，或清单与名单函数
    /// 对不上，这里红。
    #[test]
    fn every_msg_type_is_classified_in_both_directions() {
        use BrowserFrameUse::*;
        let types = proto_msg_types();
        // 解析没失灵的锚点。
        assert!(types.contains(&("TYPE_OUTPUT", 0)));
        assert!(types.contains(&("TYPE_SNAPSHOT_V2", 57)));

        let values = |list: &[MsgType]| list.iter().map(|t| *t as i32).collect::<Vec<i32>>();
        let forwarded = values(&browser_forwarded_encrypted());
        let never = values(&browser_never_forwarded());
        let device_blocked = values(&device_never_sends());
        for (name, value) in &types {
            let t = MsgType::try_from(*value)
                .unwrap_or_else(|e| panic!("{name}={} 不在生成的枚举里: {e}", value));
            assert_eq!(t.as_str_name(), *name, "{name}: 生成的枚举名与 proto 不一致");
            let listed_forwarded = forwarded.contains(value);
            let listed_never = never.contains(value);
            assert_ne!(
                listed_forwarded, listed_never,
                "{name}: 浏览器→设备的两个清单里要么没列，要么列了两遍"
            );
            let plaintext = browser_forwarded_plaintext().contains(&t);
            let via_arm = browser_forwarded_encrypted_arm().contains(&t);
            let expected = match (listed_forwarded, plaintext) {
                // 这两个走专门分支，逐帧校验（sender 绑定、形状）通过后才转发；
                // 行为扫描用的通用探测帧过不了，所以列在「不下发设备」清单里。
                (false, _) if matches!(t, MsgType::TypeP2pSignal | MsgType::TypeP2pAck) => {
                    ForwardViaArm
                }
                (false, _) => TerminatesAtOmts,
                (true, true) if t == MsgType::TypeKill => KillOwnSession,
                (true, true) => ForwardViaArm,
                (true, false) if via_arm => ForwardEncryptedArm,
                (true, false) => ForwardEncrypted,
            };
            let actual = browser_to_device(t);
            // 终止在 omts 与默认拒绝，到了分发处都是不下发设备，这里允许互换。
            let same_effect = actual == expected
                || matches!(
                    (expected, actual),
                    (TerminatesAtOmts, Deny) | (Deny, TerminatesAtOmts)
                );
            assert!(
                same_effect,
                "{name}: 名单函数说 {actual:?}，测试清单说 {expected:?}"
            );
            assert_eq!(
                device_may_send(t),
                !device_blocked.contains(value),
                "{name}: 设备方向黑名单与测试清单不一致"
            );
        }
        for v in forwarded.iter().chain(&never).chain(&device_blocked) {
            assert!(
                types.iter().any(|(_, value)| value == v),
                "type#{v} 在测试清单里，但 proto 里没有这个类型"
            );
        }
    }

    fn probe_type_numbers() -> Vec<i32> {
        // 0..=max+1 覆盖枚举内的全部值、已退役的 32 / 33，和一个枚举外的数；
        // 再加两个远的。
        (0..=max_proto_type_value() + 1).chain([255, i32::MAX]).collect()
    }

    /// 把一个类型号当浏览器帧发给 `sess1`，返回这一帧和设备写队列里收到的
    /// 全部二进制帧。
    async fn send_browser_frame_as_type(
        hub: &RelayHub,
        store: &omts_storage::Store,
        client_rx: &mut mpsc::Receiver<OutFrame>,
        raw_type: i32,
        kv: u32,
    ) -> (Vec<u8>, Vec<Vec<u8>>) {
        let header = Header {
            sid: "sess1".to_string(),
            r#type: raw_type,
            kv,
            seq: 1,
            // P2P_SIGNAL 没有它会被直接丢，给它以免测不到类型名单
            req_id: "req-1".to_string(),
            ..Default::default()
        };
        let frame = encode_frame(&header, b"body").unwrap();
        hub.handle_browser_message("sess1", &frame, store).await;
        let mut got = Vec::new();
        while let Ok(OutFrame::Binary(b)) = client_rx.try_recv() {
            got.push(b);
        }
        (frame, got)
    }

    /// 行为扫描：每个类型号各发一帧，只有清单里的类型能到达设备，且必须是
    /// 原样的一帧。proto 加了类型而清单没跟上 → 这里红。
    #[tokio::test]
    async fn browser_sweep_only_listed_types_reach_the_device() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (_conn, _browser_rx) = hub.register_browser("sess1");

        let sweeps = [
            (0, browser_forwarded_plaintext()),
            (1, browser_forwarded_encrypted()),
        ];
        for (kv, expected) in sweeps {
            let expected: Vec<i32> = expected.iter().map(|t| *t as i32).collect();
            for raw in probe_type_numbers() {
                let (frame, got) =
                    send_browser_frame_as_type(&hub, &store, &mut client_rx, raw, kv).await;
                let label = format!("kv={kv} {}", type_label(raw));
                if expected.contains(&raw) {
                    assert_eq!(got, vec![frame], "{label}: 应当恰好原样转发这一帧");
                } else {
                    assert!(
                        got.is_empty(),
                        "{label}: 不在浏览器→设备名单里，却有 {} 帧到了设备",
                        got.len()
                    );
                }
            }
        }
    }

    /// W2-01 主症状：浏览器能把自己的 handoff / reconnect_hint / takeover_complete
    /// 送到自己的设备，omtc 把它们当 omts 指令执行（退出 transport、改连别的
    /// 节点、提前打开输出转发）。
    #[tokio::test]
    async fn browser_cannot_inject_server_only_control_frames() {
        use MsgType::*;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess1");

        for t in [
            TypeHandoff,
            TypeTakeoverComplete,
            TypeClientDisconnected,
            TypeDeviceReconnected,
            TypeStatus,
            TypeSnapshotBegin,
            TypeMoved,
            TypeReconnectHint,
        ] {
            let mut header = Header {
                sid: "sess1".to_string(),
                r#type: t as i32,
                // 带上会被 omtc 用到的字段：node_id=9 让它改连 /n9/
                node_id: 9,
                ..Default::default()
            };
            for kv in [0, 1] {
                header.kv = kv;
                let frame = encode_frame(&header, b"").unwrap();
                hub.handle_browser_message("sess1", &frame, &store).await;
                assert!(
                    client_rx.try_recv().is_err(),
                    "kv={kv} {t:?}: 服务端专有的控制帧到了设备"
                );
            }
        }
        // 设备在线，浏览器不该被误导成「设备离线」。
        assert!(
            browser_rx.try_recv().is_err(),
            "被拒的帧不该让浏览器收到 offline 状态"
        );
    }

    /// 浏览器只能关自己这条 WS 的会话。以前 kill{sid=任意} 明文直达设备，
    /// omtc 会结束那个会话的 PTY 并清掉它的 last-page 缓存。
    #[tokio::test]
    async fn browser_kill_is_bound_to_its_own_session() {
        use MsgType::*;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-1", "running").await;
        seed_session_on_device(&store, "dev1", "sess-2", "running").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-1", "dev1", "key1");
        hub.set_session_route("sess-2", "dev1", "key1");
        let (_conn, _browser_rx) = hub.register_browser("sess-1");

        for foreign in ["sess-2", "", "sess-1x"] {
            let frame = forge_relay_frame(TypeKill, foreign, b"");
            hub.handle_browser_message("sess-1", &frame, &store).await;
            assert!(
                client_rx.try_recv().is_err(),
                "kill{{sid={foreign:?}}} 从 sess-1 的连接发出，却到了设备"
            );
        }

        let own = forge_relay_frame(TypeKill, "sess-1", b"");
        hub.handle_browser_message("sess-1", &own, &store).await;
        assert_eq!(
            client_rx.try_recv().expect("关自己会话的 kill 应当转发"),
            OutFrame::Binary(own)
        );
    }

    /// known #1：帧头写别的会话 id 的数据帧不再转发。帧只会送到连接会话所属的
    /// 设备，设备却会按帧头那个会话的密钥解密、往那个会话上套用。
    #[tokio::test]
    async fn browser_frame_naming_another_session_is_dropped() {
        use MsgType::*;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev1", "sess-1", "running").await;
        seed_session_on_device(&store, "dev1", "sess-2", "running").await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-1", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser("sess-1");

        for t in [
            TypeInput,
            TypeFileUploadChunk,
            TypeFileOp,
            TypeResize,
            TypeFilesCwd,
            TypeAuth,
            TypeRekey,
        ] {
            let header = Header {
                sid: "sess-2".to_string(),
                r#type: t as i32,
                kv: 1,
                seq: 1,
                ..Default::default()
            };
            for kv in [0, 1] {
                let mut header = header.clone();
                header.kv = kv;
                let frame = encode_frame(&header, b"x").unwrap();
                hub.handle_browser_message_for_conn("sess-1", &conn, &frame, &store)
                    .await;
                assert!(
                    client_rx.try_recv().is_err(),
                    "kv={kv} {t:?}: 帧头 sid=sess-2，却经 sess-1 的连接到了设备"
                );
            }
        }

        // 帧头就是连接会话时照常转发。
        let own = forge_seq_frame(TypeInput, "sess-1", 1, b"x");
        hub.handle_browser_message_for_conn("sess-1", &conn, &own, &store)
            .await;
        assert_eq!(
            client_rx.try_recv().expect("自己会话的 input 应当转发"),
            OutFrame::Binary(own)
        );
    }

    /// known #1 附带建议：明文的 Data 帧在中继侧早拒。omtc 的解码入口本来就
    /// 拒收，但每收一帧都会计入 ingress 断路器——持 JWT 的人可以借此让设备的
    /// WS 反复被断开。
    #[tokio::test]
    async fn browser_plaintext_data_frame_is_dropped() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (_conn, _browser_rx) = hub.register_browser("sess1");

        let encrypted_only: Vec<MsgType> = browser_forwarded_encrypted()
            .into_iter()
            .filter(|t| !browser_forwarded_plaintext().contains(t))
            .collect();
        assert_eq!(
            encrypted_only.len(),
            13,
            "清单变了就同步改这里"
        );
        for t in encrypted_only {
            let frame = forge_relay_frame(t, "sess1", b"plaintext");
            hub.handle_browser_message("sess1", &frame, &store).await;
            assert!(
                client_rx.try_recv().is_err(),
                "{t:?}: 明文的端到端数据帧到了设备"
            );
        }
    }

    /// 离线闸不变：设备不在线时，被拒的类型照旧让浏览器拿到 offline 状态，
    /// 不能静默吞掉（qwen review BUG 2）。
    #[tokio::test]
    async fn rejected_browser_frame_still_reports_offline_when_device_is_gone() {
        use MsgType::*;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        hub.set_session_route("sess1", "dev-ghost", "key1");
        let (_conn, mut browser_rx) = hub.register_browser("sess1");

        for t in [TypeHandoff, TypeReconnectHint, TypeKill, TypeInput] {
            let frame = forge_relay_frame(t, "sess1", b"");
            hub.handle_browser_message("sess1", &frame, &store).await;
            let of = browser_rx
                .try_recv()
                .unwrap_or_else(|e| panic!("{t:?}: 设备离线时浏览器应收到 offline 状态: {e}"));
            let msg = omt_common::proto::frame_to_terminal_msg(&of).expect("decode reply");
            assert_eq!(msg.msg_type, "status");
            assert_eq!(msg.status, "offline");
        }
    }

    /// 被拒的帧不许留副作用：以前 kv>0 的任何类型都会先把 sender id 绑到这条
    /// 连接上，名单必须在那之前拦。
    #[tokio::test]
    async fn rejected_browser_frame_leaves_no_sender_binding() {
        use MsgType::*;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        let mut client_rx = hub.register_client("dev1", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess1", "dev1", "key1");
        let (conn, _browser_rx) = hub.register_browser("sess1");

        let mut header = Header {
            sid: "sess1".to_string(),
            r#type: TypeHandoff as i32,
            kv: 1,
            sender_id: 7,
            ..Default::default()
        };
        let frame = encode_frame(&header, b"").unwrap();
        hub.handle_browser_message_for_conn("sess1", &conn, &frame, &store)
            .await;
        header.r#type = max_proto_type_value() + 1;
        let unknown = encode_frame(&header, b"").unwrap();
        hub.handle_browser_message_for_conn("sess1", &conn, &unknown, &store)
            .await;
        assert!(client_rx.try_recv().is_err());
        assert_ne!(
            hub.browser_bound_sender_id("sess1", &conn),
            Some(7),
            "被拒的帧不该把 sender id 绑到这条连接"
        );
    }

    /// W2-01 反方向：设备不能把 omts 专有的控制帧伪造给自己的浏览器。omta
    /// 把 handoff / takeover_complete / moved / client_disconnected /
    /// device_reconnected 当服务端控制帧，跳过解密直接信任。
    #[tokio::test]
    async fn device_cannot_forge_relay_control_frames_to_browsers() {
        use MsgType::*;
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        seed_device_and_session(&store, "dev-owner", "sess-a", "running").await;
        seed_session_on_device(&store, "dev-owner", "sess-b", "running").await;
        hub.register_client("dev-owner", "key1", "127.0.0.1", "3.13.1", "linux");
        hub.set_session_route("sess-a", "dev-owner", "key1");
        hub.set_session_route("sess-b", "dev-owner", "key1");
        let (_conn_a, mut rx_a) = hub.register_browser("sess-a");
        let (_conn_b, mut rx_b) = hub.register_browser("sess-b");

        for t in device_never_sends() {
            for sid in ["sess-a", "sess-b", ""] {
                let frame = forge_relay_frame(t, sid, b"");
                hub.handle_client_message("dev-owner", "key1", &frame, &store)
                    .await;
                assert!(
                    rx_a.try_recv().is_err(),
                    "{t:?}{{sid={sid:?}}}: 设备伪造的服务端控制帧到了浏览器"
                );
                assert!(rx_b.try_recv().is_err(), "{t:?}{{sid={sid:?}}} 到了另一个会话的浏览器");
            }
        }

        // SNAPSHOT_BEGIN 的 proto 注释写的是 server → browser，但 omtc 自己会发
        // （旧版快照），不能被黑名单误伤。
        let begin = forge_relay_frame(TypeSnapshotBegin, "sess-a", b"");
        hub.handle_client_message("dev-owner", "key1", &begin, &store)
            .await;
        assert_eq!(
            rx_a.try_recv().expect("omtc 自己发的 snapshot_begin 应当照常转发"),
            begin
        );
    }

    /// 设备方向用黑名单的理由：枚举外的旧值 33（已退役的首装引导认证应答）
    /// 和未来的新类型号照旧按 output 转发，行为不变。
    #[tokio::test]
    async fn device_type_numbers_outside_the_enum_still_reach_the_browser() {
        let hub = test_hub();
        let (store, _dir) = mk_store().await;
        hub.set_session_route("sess-a", "dev-owner", "key1");
        let (_conn, mut rx) = hub.register_browser("sess-a");

        for raw in [33, max_proto_type_value() + 1] {
            let frame = forge_raw_frame(raw, "sess-a", b"");
            hub.handle_client_message("dev-owner", "key1", &frame, &store)
                .await;
            assert_eq!(
                rx.try_recv().unwrap_or_else(|e| panic!("type#{raw} 应当照旧转发: {e}")),
                frame
            );
        }
    }

    fn forge_raw_frame(raw_type: i32, sid: &str, body: &[u8]) -> Vec<u8> {
        let header = Header {
            sid: sid.to_string(),
            r#type: raw_type,
            ..Default::default()
        };
        encode_frame(&header, body).unwrap()
    }

    #[test]
    fn admit_browser_frame_table() {
        use MsgType::*;
        let h = |raw: i32, kv: u32, sid: &str| Header {
            sid: sid.to_string(),
            r#type: raw,
            kv,
            ..Default::default()
        };
        // 名单内：加密 + 自己的会话
        assert_eq!(
            admit_browser_frame(TypeInput as i32, &h(TypeInput as i32, 1, "s1"), "s1"),
            Ok(())
        );
        // 名单内但明文
        assert_eq!(
            admit_browser_frame(TypeInput as i32, &h(TypeInput as i32, 0, "s1"), "s1"),
            Err(DropReason::Plaintext)
        );
        // 名单内但帧头是别的会话（明文与否都先报 sid）
        assert_eq!(
            admit_browser_frame(TypeInput as i32, &h(TypeInput as i32, 1, "s2"), "s1"),
            Err(DropReason::SidMismatch)
        );
        assert_eq!(
            admit_browser_frame(TypeKill as i32, &h(TypeKill as i32, 0, "s2"), "s1"),
            Err(DropReason::SidMismatch)
        );
        assert_eq!(
            admit_browser_frame(TypeResize as i32, &h(TypeResize as i32, 1, "s2"), "s1"),
            Err(DropReason::SidMismatch)
        );
        // kill 关自己的会话：明文也放行
        assert_eq!(
            admit_browser_frame(TypeKill as i32, &h(TypeKill as i32, 0, "s1"), "s1"),
            Ok(())
        );
        // RESIZE / FILES_CWD 经专门分支转发，但都是不得明文的端到端数据帧
        // （FILES_CWD 属 Class A、RESIZE 属 Data）：明文在入口就拒（codex relay-p3：omtc 的解码入口本来就拒收，中继
        // 转发过去只会白占设备的 ingress 断路器额度），加密的照常放行。
        for t in browser_forwarded_encrypted_arm() {
            let raw = t as i32;
            assert_eq!(
                admit_browser_frame(raw, &h(raw, 0, "s1"), "s1"),
                Err(DropReason::Plaintext),
                "{t:?}: 明文帧不该过入口"
            );
            assert_eq!(
                admit_browser_frame(raw, &h(raw, 1, "s1"), "s1"),
                Ok(()),
                "{t:?}: 加密帧应当放行"
            );
        }
        // 服务端专有 / 在 omts 终止的类型
        assert_eq!(
            admit_browser_frame(TypeHandoff as i32, &h(TypeHandoff as i32, 0, "s1"), "s1"),
            Err(DropReason::FrameType)
        );
        assert_eq!(
            admit_browser_frame(TypeSignedMetaPut as i32, &h(TypeSignedMetaPut as i32, 0, "s1"), "s1"),
            Err(DropReason::FrameType)
        );
        // 在 omts 终止的帧不看帧头会话（专门分支自己用连接会话）
        assert_eq!(
            admit_browser_frame(TypeP2pGrant as i32, &h(TypeP2pGrant as i32, 0, ""), "s1"),
            Ok(())
        );
        // 枚举外：已退役的 32 / 33、未来才有的值
        let beyond = max_proto_type_value() + 1;
        for raw in [32, 33, beyond, i32::MAX] {
            assert_eq!(
                admit_browser_frame(raw, &h(raw, 1, "s1"), "s1"),
                Err(DropReason::FrameType),
                "type#{raw}"
            );
        }
    }

    #[test]
    fn drop_log_gate_emits_once_per_interval_and_counts_the_rest() {
        let t0 = Instant::now();
        let mut gate = DropLogGate::default();
        assert_eq!(gate.admit(t0), Some(0), "第一条放行");
        assert_eq!(gate.admit(t0 + Duration::from_secs(1)), None);
        assert_eq!(gate.admit(t0 + Duration::from_secs(2)), None);
        assert_eq!(
            gate.admit(t0 + DROP_LOG_INTERVAL),
            Some(2),
            "窗口过后放行，并报出压掉的条数"
        );
        assert_eq!(gate.admit(t0 + DROP_LOG_INTERVAL + Duration::from_secs(59)), None);
        assert_eq!(gate.admit(t0 + 2 * DROP_LOG_INTERVAL), Some(1));
    }
}
