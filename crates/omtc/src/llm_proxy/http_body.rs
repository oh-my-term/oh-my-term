use super::MAX_REQ_BODY_BYTES;
use tokio::io::{AsyncBufReadExt, AsyncReadExt};

pub(super) async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_remaining: usize,
) -> Result<Option<String>, String> {
    let mut raw = Vec::new();
    loop {
        let avail = reader
            .fill_buf()
            .await
            .map_err(|e| format!("read header: {e}"))?;
        if avail.is_empty() {
            if raw.is_empty() {
                return Ok(None);
            }
            break;
        }
        let nl_pos = avail.iter().position(|&b| b == b'\n');
        let take = match nl_pos {
            Some(pos) => pos + 1,
            None => avail.len(),
        };
        if raw.len().saturating_add(take) > max_remaining {
            return Err("request headers too large".into());
        }
        raw.extend_from_slice(&avail[..take]);
        reader.consume(take);
        if nl_pos.is_some() {
            break;
        }
    }
    String::from_utf8(raw)
        .map(Some)
        .map_err(|_| "non-UTF8 HTTP header".to_string())
}

pub(super) async fn read_chunked_body<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Vec<u8>, String> {
    const MAX_CHUNK_SIZE_LINE: usize = 1024;
    const MAX_TRAILER_BYTES: usize = 8192;
    let mut out = Vec::new();
    loop {
        let Some(size_line) = read_bounded_line(reader, MAX_CHUNK_SIZE_LINE)
            .await
            .map_err(|e| format!("chunk size line {e}"))?
        else {
            return Err("unexpected EOF in chunked body".into());
        };
        let hex_part = size_line.trim().split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("invalid chunk size {hex_part:?}"))?;
        if chunk_len == 0 {
            let mut trailer_rem = MAX_TRAILER_BYTES;
            loop {
                if trailer_rem == 0 {
                    return Err("chunked trailers too large".into());
                }
                let Some(trailer) = read_bounded_line(reader, trailer_rem)
                    .await
                    .map_err(|e| format!("chunk trailer {e}"))?
                else {
                    break;
                };
                trailer_rem = trailer_rem.saturating_sub(trailer.len());
                if trailer.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        if out.len().saturating_add(chunk_len) > MAX_REQ_BODY_BYTES {
            return Err("chunked request body exceeds limit".into());
        }
        let mut buf = vec![0u8; chunk_len];
        reader
            .read_exact(&mut buf)
            .await
            .map_err(|e| format!("read chunk bytes: {e}"))?;
        out.extend_from_slice(&buf);
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|e| format!("read chunk crlf: {e}"))?;
    }
    Ok(out)
}
