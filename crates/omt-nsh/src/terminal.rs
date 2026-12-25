//! One explicitly attached PTY. NSH owns emulation. Keep at most one
//! outstanding read in the UI and use the kernel's byte credit window.
use crate::Reply;
use omt_exec::pty_client::{self, ClientEvent, PtyClient};
use serde_json::json;
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

pub const COLS: u16 = 88;
pub const ROWS: u16 = 26;

#[derive(Default)]
struct Output {
    bytes: Vec<u8>,
    ready: bool,
    complete: bool,
    reset: bool,
    notice: String,
    consumed: u64,
}

impl Output {
    // PTY reads can end inside a UTF-8 codepoint. Keep an incomplete
    // suffix for the next batch, replacing only actual invalid bytes.
    fn take_text(&mut self) -> String {
        let mut offset = 0;
        while let Err(err) = std::str::from_utf8(&self.bytes[offset..]) {
            offset += err.valid_up_to();
            if let Some(len) = err.error_len() {
                offset += len;
            } else if self.complete {
                // No more bytes can complete this codepoint. Flush it as U+FFFD.
                break;
            } else {
                let tail = self.bytes.split_off(offset);
                let complete = std::mem::replace(&mut self.bytes, tail);
                return String::from_utf8_lossy(&complete).into_owned();
            }
        }
        let text = String::from_utf8_lossy(&self.bytes).into_owned();
        self.bytes.clear();
        text
    }

    fn take_chunk(&mut self, connected: bool) -> serde_json::Value {
        json!({
            "data": self.take_text(),
            "reset": std::mem::take(&mut self.reset),
            "notice": self.notice,
            "ready": self.ready && connected,
            "alive": !self.complete,
        })
    }

    fn apply(&mut self, event: ClientEvent) {
        match event {
            ClientEvent::Data(data) => {
                self.bytes.extend_from_slice(&data);
                self.consumed += data.len() as u64;
            }
            ClientEvent::SnapshotBegin => {
                self.ready = false;
                self.bytes.clear();
                self.reset = true;
            }
            ClientEvent::ReplayEnd | ClientEvent::SnapshotEnd { .. } => self.ready = true,
            ClientEvent::Exit { .. } | ClientEvent::Evicted => {
                self.ready = false;
                self.notice = "会话已结束或被其他客户端接管".into();
            }
            ClientEvent::CapWarning { remain_sec } => self.notice = format!("剩余 {remain_sec} 秒"),
            _ => {}
        }
    }
}

// The socket reader can close while final events are still queued. Only
// dropping the sender's callback guarantees all of them were delivered,
// including when the connection ends without an Exit frame.
struct OutputSender(Arc<Mutex<Output>>);

impl OutputSender {
    fn send(&self, event: ClientEvent) {
        if let Ok(mut state) = self.0.lock() {
            state.apply(event);
        }
    }
}

impl Drop for OutputSender {
    fn drop(&mut self) {
        if let Ok(mut state) = self.0.lock() {
            state.ready = false;
            state.complete = true;
        }
    }
}

pub struct Terminal {
    pub exec_id: String,
    client: Arc<PtyClient>,
    screen: Arc<Mutex<Output>>,
}

impl Terminal {
    pub fn attach(dir: &Path, id: &str) -> Result<Self, String> {
        let screen = Arc::new(Mutex::new(Output::default()));
        let sink = OutputSender(screen.clone());
        let attached = pty_client::attach(
            dir,
            id,
            0,
            COLS,
            ROWS,
            Box::new(move |event| sink.send(event)),
        )
        .map_err(|err| err.message())?;
        Ok(Self {
            exec_id: id.into(),
            screen,
            client: attached.client,
        })
    }

    pub fn read(&self) -> Reply {
        let mut state = self.screen.lock().map_err(|_| "终端不可用")?;
        let consumed = std::mem::take(&mut state.consumed);
        let result = state.take_chunk(self.client.is_alive());
        drop(state);
        if consumed > 0 {
            self.client.ack(consumed);
        }
        Ok(result)
    }

    pub fn resize(&self, params: &serde_json::Value) -> Result<(), String> {
        let cells = |key: &str| {
            params[key]
                .as_u64()
                .filter(|v| (1..=1000).contains(v))
                .map(|v| v as u16)
                .ok_or("终端尺寸无效")
        };
        self.client.resize(cells("cols")?, cells("rows")?)
    }

    pub fn input(&self, text: &str) -> Result<(), String> {
        if !self.screen.lock().map_err(|_| "终端不可用")?.ready || !self.client.is_alive() {
            return Err("终端尚未就绪".into());
        }
        self.client.write_input(text.as_bytes())
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        self.client.detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closed_socket_keeps_polling_until_the_last_data_and_exit_are_delivered() {
        let screen = Arc::new(Mutex::new(Output::default()));
        let sender = OutputSender(screen.clone());
        sender.send(ClientEvent::ReplayEnd);
        sender.send(ClientEvent::Data(vec![0xe4]));

        // Reader has closed. Hold the sender just before its last callbacks.
        let gap = screen.lock().unwrap().take_chunk(false);
        assert_eq!(gap["data"], "");
        assert_eq!(gap["ready"], false);
        assert_eq!(gap["alive"], true);

        sender.send(ClientEvent::Data(vec![0xb8, 0xad]));
        sender.send(ClientEvent::Exit {
            code: Some(0),
            kill_reason: None,
        });
        drop(sender);
        let last = screen.lock().unwrap().take_chunk(false);
        assert_eq!(last["data"], "中");
        assert_eq!(last["notice"], "会话已结束或被其他客户端接管");
        assert_eq!(last["ready"], false);
        assert_eq!(last["alive"], false);
    }

    #[test]
    fn eof_without_exit_flushes_the_incomplete_utf8_suffix_once() {
        let screen = Arc::new(Mutex::new(Output::default()));
        let sender = OutputSender(screen.clone());
        sender.send(ClientEvent::ReplayEnd);
        sender.send(ClientEvent::Data(vec![b'x', 0xe4]));
        drop(sender);
        let mut output = screen.lock().unwrap();
        let last = output.take_chunk(false);
        assert_eq!(last["data"], "x�");
        assert_eq!(last["alive"], false);
        assert_eq!(last["ready"], false);
        assert_eq!(output.take_chunk(false)["data"], "");
    }

    #[test]
    fn terminal_preserves_split_characters_and_discards_pre_snapshot_output() {
        let mut out = Output::default();
        out.apply(ClientEvent::Data(vec![0xff, 0xe4]));
        assert_eq!(out.take_text(), "�");
        out.apply(ClientEvent::Data(vec![0xb8, 0xad]));
        assert_eq!(out.take_text(), "中");
        out.apply(ClientEvent::ReplayEnd);
        assert!(out.ready);
        out.apply(ClientEvent::Data(vec![1, 2]));
        out.apply(ClientEvent::SnapshotBegin);
        assert!(out.reset && !out.ready);
        out.apply(ClientEvent::Data(vec![65]));
        out.apply(ClientEvent::SnapshotEnd { offset: 4 });
        assert_eq!(out.take_text(), "A");
        assert_eq!(out.consumed, 7);
        out.apply(ClientEvent::Evicted);
        assert!(!out.ready);
    }
}
