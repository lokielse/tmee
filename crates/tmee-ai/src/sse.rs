//! Server-sent events, as far as chat completions use them.

/// Collects bytes and gives back the `data` of each complete event.
#[derive(Default)]
pub(crate) struct Decoder {
    /// Bytes after the last complete line. Decoded per line, so characters may be split anywhere.
    rest: Vec<u8>,
    data: Vec<String>,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) -> Vec<String> {
        self.rest.extend_from_slice(bytes);
        let mut events = Vec::new();
        let mut from = 0;
        while let Some(len) = self.rest[from..].iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&self.rest[from..from + len]).into_owned();
            from += len + 1;
            self.line(line.trim_end_matches('\r'), &mut events);
        }
        self.rest.drain(..from);
        events
    }

    /// The last event, when the server left out the empty line after it.
    pub fn finish(mut self) -> Vec<String> {
        self.push(b"\n\n")
    }

    fn line(&mut self, line: &str, events: &mut Vec<String>) {
        if line.is_empty() {
            if !self.data.is_empty() {
                events.push(std::mem::take(&mut self.data).join("\n"));
            }
        } else if let Some(d) = line.strip_prefix("data:") {
            self.data.push(d.strip_prefix(' ').unwrap_or(d).into());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_survive_any_split() {
        let text = ": hi\r\ndata: 会议\r\n\r\nevent: x\ndata:b\ndata: c\n\ndata: last";
        for size in 1..text.len() {
            let mut d = Decoder::default();
            let mut events: Vec<String> = text.as_bytes().chunks(size).flat_map(|c| d.push(c)).collect();
            events.extend(d.finish());
            assert_eq!(events, ["会议", "b\nc", "last"], "{size}");
        }
    }
}
