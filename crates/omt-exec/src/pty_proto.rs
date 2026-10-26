//! KTD2：shim 与桌面端之间的 PTY 帧协议。每个 exec 一个 Unix socket
//! （`<rt>/pty/<hash>.sock`），帧 = 1 字节类型 + 4 字节大端长度 + 载荷。
//! PTY 字节走二进制 Data 帧；控制消息（hello / resize / exit / snapshot
//! 起止 / cap 预警 / evicted）走小 JSON 帧。
//!
//! 偏移约定（KTD3 的环形缓冲）：shim 维护单调递增的字节偏移；
//! 服务端 Hello 携带「随后 Data 帧的起始偏移」，客户端每收一个 Data 帧
//! 累加载荷长度，重连时把它作为 lastOffset 带回——仍在环形缓冲内则补发
//! 原始字节增量，否则发快照（快照后的偏移由 SnapshotEnd 权威给出）。

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

/// 协议版本；不兼容时客户端报告 incompatible（R13 恢复流程的入口）。
pub const PROTO_VERSION: u32 = 1;

/// 单帧载荷上限（防御坏长度头撑爆内存；Data 帧按 reader 的 64 KiB 块产出，
/// 快照内容按屏大小远小于此值）。
pub const MAX_FRAME_PAYLOAD: usize = 4 * 1024 * 1024;

pub const FRAME_HEADER_LEN: usize = 5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    /// 二进制载荷：PTY 原始字节（客户端→服务端 = 终端输入）。
    Data = 1,
    /// 连接握手：c2s {proto, lastOffset, cols, rows} / s2c {proto, shimVersion, execId, offset}。
    Hello = 2,
    /// c2s {cols, rows}：窗口尺寸变化。
    Resize = 3,
    /// s2c {code?, signal?, killReason?}：harness 终态。
    Exit = 4,
    /// s2c：快照开始，随后的 Data 帧为快照内容（不对应环形缓冲字节）。
    SnapshotBegin = 5,
    /// s2c {offset}：快照结束；offset 为权威偏移，之后恢复实时字节。
    SnapshotEnd = 6,
    /// s2c {remainSec}：距时长上限的预警（R31，U10）。
    CapWarning = 7,
    /// s2c：另一客户端接管了连接，本端被踢（不自动重连）。
    Evicted = 8,
    /// c2s {}：客户端积压溢出后主动请求快照。
    SnapshotRequest = 9,
    /// s2c {}：增量回放结束、实时流开始（F-TERM-37：回放期间客户端暂停
    /// 输入转发，收到本帧后恢复——回放里的 DA/DSR 查询不应被应答）。
    ReplayEnd = 10,
}

impl FrameType {
    fn from_u8(raw: u8) -> Option<Self> {
        Some(match raw {
            1 => FrameType::Data,
            2 => FrameType::Hello,
            3 => FrameType::Resize,
            4 => FrameType::Exit,
            5 => FrameType::SnapshotBegin,
            6 => FrameType::SnapshotEnd,
            7 => FrameType::CapWarning,
            8 => FrameType::Evicted,
            9 => FrameType::SnapshotRequest,
            10 => FrameType::ReplayEnd,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloClient {
    pub proto: u32,
    pub last_offset: u64,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloServer {
    pub proto: u32,
    /// shim 自身版本（升级检测；R13）。
    pub shim_version: String,
    pub exec_id: String,
    /// 随后 Data 帧的起始偏移（增量回放 = 客户端 lastOffset；快照路径无意义，
    /// 以 SnapshotEnd 为准）。
    pub offset: u64,
    /// 桌面端连接代（F-TERM-87）——由 terminal.rs 的 sink 在转发时注入
    /// （协议层透传，旧客户端忽略）；attach resolve 之前前端就能带上正确
    /// 的代号回报 ack，回放字节的 ack 不再丢失。默认 0 = 未注入。
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resize {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitFrame {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// "user" | "maxduration" | "external-<n>"
    pub kill_reason: Option<String>,
}

pub fn encode_frame(kind: FrameType, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(FRAME_HEADER_LEN + payload.len());
    frame.push(kind as u8);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// 写一帧（小控制帧用；Data 帧走预编码队列）。
pub fn write_frame(
    stream: &mut UnixStream,
    kind: FrameType,
    payload: &[u8],
) -> std::io::Result<()> {
    stream.write_all(&encode_frame(kind, payload))
}

/// 读一帧；Ok(None) = 对端关闭（EOF 在帧边界）。
pub fn read_frame(stream: &mut UnixStream) -> std::io::Result<Option<(FrameType, Vec<u8>)>> {
    let mut header = [0u8; FRAME_HEADER_LEN];
    match stream.read_exact(&mut header) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let kind = FrameType::from_u8(header[0]).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("未知帧类型 {}", header[0]),
        )
    })?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > MAX_FRAME_PAYLOAD {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("帧载荷 {len} 超过上限 {MAX_FRAME_PAYLOAD}"),
        ));
    }
    let mut payload = vec![0u8; len];
    if len == 0 {
        return Ok(Some((kind, payload)));
    }
    stream.read_exact(&mut payload)?;
    Ok(Some((kind, payload)))
}

// ── 控制帧的 JSON 编解码 ──────────────────────────────────────────────────

fn to_json(value: &impl serde::Serialize) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

pub fn encode_hello_client(hello: &HelloClient) -> Vec<u8> {
    to_json(hello)
}

pub fn encode_hello_server(hello: &HelloServer) -> Vec<u8> {
    to_json(hello)
}

pub fn decode_hello_client(payload: &[u8]) -> Option<HelloClient> {
    serde_json::from_slice(payload).ok()
}

pub fn decode_hello_server(payload: &[u8]) -> Option<HelloServer> {
    serde_json::from_slice(payload).ok()
}

pub fn encode_resize(resize: Resize) -> Vec<u8> {
    to_json(&resize)
}

pub fn decode_resize(payload: &[u8]) -> Option<Resize> {
    serde_json::from_slice(payload).ok()
}

pub fn encode_exit(exit: &ExitFrame) -> Vec<u8> {
    to_json(&exit)
}

pub fn encode_snapshot_end(offset: u64) -> Vec<u8> {
    to_json(&serde_json::json!({ "offset": offset }))
}

/// R31：距时长上限的预警（remainSec 秒）。
pub fn encode_cap_warning(remain_sec: u64) -> Vec<u8> {
    to_json(&serde_json::json!({ "remainSec": remain_sec }))
}

pub fn decode_snapshot_end(payload: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(payload)
        .ok()?
        .get("offset")?
        .as_u64()
}

impl serde::Serialize for HelloClient {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("HelloClient", 4)?;
        s.serialize_field("proto", &self.proto)?;
        s.serialize_field("lastOffset", &self.last_offset)?;
        s.serialize_field("cols", &self.cols)?;
        s.serialize_field("rows", &self.rows)?;
        s.end()
    }
}

impl<'de> serde::Deserialize<'de> for HelloClient {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Raw {
            proto: u32,
            #[serde(rename = "lastOffset", default)]
            last_offset: u64,
            #[serde(default = "default_cols")]
            cols: u16,
            #[serde(default = "default_rows")]
            rows: u16,
        }
        fn default_cols() -> u16 {
            80
        }
        fn default_rows() -> u16 {
            24
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(HelloClient {
            proto: raw.proto,
            last_offset: raw.last_offset,
            cols: raw.cols,
            rows: raw.rows,
        })
    }
}

impl serde::Serialize for HelloServer {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("HelloServer", 5)?;
        s.serialize_field("proto", &self.proto)?;
        s.serialize_field("shimVersion", &self.shim_version)?;
        s.serialize_field("execId", &self.exec_id)?;
        s.serialize_field("offset", &self.offset)?;
        s.serialize_field("generation", &self.generation)?;
        s.end()
    }
}

impl<'de> serde::Deserialize<'de> for HelloServer {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Raw {
            proto: u32,
            #[serde(rename = "shimVersion")]
            shim_version: String,
            #[serde(rename = "execId")]
            exec_id: String,
            #[serde(default)]
            offset: u64,
            #[serde(default)]
            generation: u64,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(HelloServer {
            proto: raw.proto,
            shim_version: raw.shim_version,
            exec_id: raw.exec_id,
            offset: raw.offset,
            generation: raw.generation,
        })
    }
}

impl serde::Serialize for Resize {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("Resize", 2)?;
        s.serialize_field("cols", &self.cols)?;
        s.serialize_field("rows", &self.rows)?;
        s.end()
    }
}

impl<'de> serde::Deserialize<'de> for Resize {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Raw {
            cols: u16,
            rows: u16,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Resize {
            cols: raw.cols,
            rows: raw.rows,
        })
    }
}

impl serde::Serialize for ExitFrame {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut s = serializer.serialize_struct("ExitFrame", 3)?;
        s.serialize_field("code", &self.code)?;
        s.serialize_field("signal", &self.signal)?;
        s.serialize_field("killReason", &self.kill_reason)?;
        s.end()
    }
}

impl<'de> serde::Deserialize<'de> for ExitFrame {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Raw {
            #[serde(default)]
            code: Option<i32>,
            #[serde(default)]
            signal: Option<i32>,
            #[serde(rename = "killReason", default)]
            kill_reason: Option<String>,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(ExitFrame {
            code: raw.code,
            signal: raw.signal,
            kill_reason: raw.kill_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn socket_pair() -> (UnixStream, UnixStream) {
        let (a, b) = UnixStream::pair().unwrap();
        (a, b)
    }

    #[test]
    fn frames_roundtrip_through_the_wire() {
        let (mut client, mut server) = socket_pair();
        write_frame(&mut client, FrameType::Data, b"hi\r").unwrap();
        write_frame(&mut client, FrameType::Evicted, b"{}").unwrap();
        let (kind, payload) = read_frame(&mut server).unwrap().unwrap();
        assert_eq!(kind, FrameType::Data);
        assert_eq!(payload, b"hi\r");
        let (kind, payload) = read_frame(&mut server).unwrap().unwrap();
        assert_eq!(kind, FrameType::Evicted);
        assert_eq!(payload, b"{}");
    }

    #[test]
    fn empty_payload_and_eof_are_handled() {
        let (mut client, mut server) = socket_pair();
        write_frame(&mut client, FrameType::SnapshotRequest, b"").unwrap();
        let (kind, payload) = read_frame(&mut server).unwrap().unwrap();
        assert_eq!(kind, FrameType::SnapshotRequest);
        assert!(payload.is_empty());
        drop(client);
        assert!(read_frame(&mut server).unwrap().is_none());
    }

    #[test]
    fn oversize_and_unknown_headers_are_rejected() {
        let (mut client, mut server) = socket_pair();
        let mut bad = encode_frame(FrameType::Data, b"x");
        bad[1] = 0xff; // 长度头撑爆
        client.write_all(&bad).unwrap();
        let err = read_frame(&mut server).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let (mut client2, mut server2) = socket_pair();
        client2.write_all(&[77, 0, 0, 0, 0]).unwrap();
        let err = read_frame(&mut server2).unwrap_err();
        assert!(err.to_string().contains("帧类型"), "{err}");
    }

    #[test]
    fn control_json_shapes_are_stable() {
        let hello_c = encode_hello_client(&HelloClient {
            proto: 1,
            last_offset: 42,
            cols: 120,
            rows: 36,
        });
        assert_eq!(
            String::from_utf8(hello_c.clone()).unwrap(),
            r#"{"proto":1,"lastOffset":42,"cols":120,"rows":36}"#
        );
        assert_eq!(
            decode_hello_client(&hello_c).unwrap(),
            HelloClient {
                proto: 1,
                last_offset: 42,
                cols: 120,
                rows: 36
            }
        );
        // lastOffset/cols/rows 缺省可读（防御：老客户端字段缺失不崩）
        assert_eq!(
            decode_hello_client(br#"{"proto":1}"#).unwrap(),
            HelloClient {
                proto: 1,
                last_offset: 0,
                cols: 80,
                rows: 24
            }
        );

        let hello_s = encode_hello_server(&HelloServer {
            proto: 1,
            shim_version: "0.6.6".into(),
            exec_id: "exec-x".into(),
            offset: 99,
            generation: 0,
        });
        assert_eq!(
            decode_hello_server(&hello_s).unwrap(),
            HelloServer {
                proto: 1,
                shim_version: "0.6.6".into(),
                exec_id: "exec-x".into(),
                offset: 99,
                generation: 0
            }
        );

        let exit = encode_exit(&ExitFrame {
            code: Some(1),
            signal: None,
            kill_reason: Some("maxduration".into()),
        });
        assert!(
            String::from_utf8(exit)
                .unwrap()
                .contains(r#""killReason":"maxduration""#),
            "killReason 键名稳定"
        );
        assert_eq!(decode_snapshot_end(&encode_snapshot_end(7)).unwrap(), 7);
        assert_eq!(
            decode_resize(&encode_resize(Resize {
                cols: 100,
                rows: 30
            }))
            .unwrap(),
            Resize {
                cols: 100,
                rows: 30
            }
        );
    }
}
