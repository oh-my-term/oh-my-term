use super::gemini;
use tokio::{net::TcpStream, io::AsyncWriteExt};

pub(super) async fn write_upstream_error(sock: &mut TcpStream, err: reqwest::Error) {
    if err.is_timeout() {
        write_simple_error(
            sock,
            504,
            "upstream timed out before sending response headers",
        )
        .await;
    } else {
        write_simple_error(sock, 502, &format!("upstream error: {}", err.without_url())).await;
    }
}

pub(super) async fn request_error(sock: &mut TcpStream, gemini_path: bool, code: u16, msg: &str) {
    if gemini_path {
        let _ = gemini::fail(sock, code, "PROXY_REQUEST", msg).await;
    } else {
        write_simple_error(sock, code, msg).await;
    }
}

pub(super) async fn write_simple_error(sock: &mut TcpStream, code: u16, msg: &str) {
    let body = serde_json::json!({ "error": msg }).to_string();
    let resp = format!(
        "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = sock.write_all(resp.as_bytes()).await;
    let _ = sock.flush().await;
}
