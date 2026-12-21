use std::sync::Mutex;

pub struct LogRingBuffer {
    inner: Mutex<LogRingInner>,
}

struct LogRingInner {
    entries: Vec<String>,
    size: usize,
    pos: usize,
    full: bool,
}

impl LogRingBuffer {
    pub fn new(n: usize) -> Self {
        Self {
            inner: Mutex::new(LogRingInner {
                entries: vec![String::new(); n],
                size: n,
                pos: 0,
                full: false,
            }),
        }
    }

    pub fn push(&self, line: &str) {
        let mut inner = self.inner.lock().unwrap();
        for part in line.split('\n') {
            let part = part.trim_end_matches('\r');
            if part.is_empty() {
                continue;
            }
            let pos = inner.pos;
            inner.entries[pos] = part.to_string();
            inner.pos = (pos + 1) % inner.size;
            if inner.pos == 0 {
                inner.full = true;
            }
        }
    }

    pub fn lines(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        if !inner.full {
            return inner.entries[..inner.pos].to_vec();
        }
        let mut result = Vec::with_capacity(inner.size);
        result.extend_from_slice(&inner.entries[inner.pos..]);
        result.extend_from_slice(&inner.entries[..inner.pos]);
        result
    }
}
