use std::future::Future;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use stable_checkout::{process_order, InfraiClient};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = InfraiClient::from_env()?;
    let listener = TcpListener::bind("127.0.0.1:8080")?;
    println!("checkout-service listening on http://127.0.0.1:8080");
    for stream in listener.incoming() {
        match stream { Ok(stream) => serve(stream, &client), Err(error) => eprintln!("accept error: {error}") }
    }
    Ok(())
}

fn serve(mut stream: TcpStream, client: &InfraiClient) {
    let mut bytes = [0_u8; 4096];
    let count = match stream.read(&mut bytes) { Ok(count) => count, Err(_) => return };
    let request = String::from_utf8_lossy(&bytes[..count]);
    let line = request.lines().next().unwrap_or_default();
    let path = line.split_whitespace().nth(1).unwrap_or_default();
    let parts: Vec<_> = path.trim_start_matches('/').split('/').collect();
    let (status, body) = if line.starts_with("POST ") && parts.as_slice().starts_with(&["checkout"]) && parts.len() == 3 {
        match block_on(process_order(client, parts[1], parts[2])) {
            Ok(update) => (200, format!(
                "{{\"order_id\":\"{}\",\"variant\":\"{}\",\"checkout\":\"{}\",\"fulfillment\":\"{}\",\"receipt\":\"{}\",\"customer_update\":\"{}\"}}",
                update.order_id, update.variant.as_str(), update.checkout, update.fulfillment,
                update.receipt, update.customer_update
            )),
            Err(error) => (error.http_status(), error_body(&error)),
        }
    } else {
        (404, "{\"error\":\"route_not_found\"}".to_string())
    };
    let reason = if status == 200 { "OK" } else { "Error" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn error_body(error: &stable_checkout::ServiceError) -> String {
    serde_json::json!({"error": format!("{error:?}")}).to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn errors_are_valid_json() {
        let error = stable_checkout::ServiceError::Dependency("quoted \"value\"\n\\".into());
        let body: serde_json::Value = serde_json::from_str(&super::error_body(&error)).unwrap();
        assert_eq!(body["error"], format!("{error:?}"));
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    struct Noop;
    impl Wake for Noop { fn wake(self: Arc<Self>) {} }
    let waker = Waker::from(Arc::new(Noop));
    let mut context = Context::from_waker(&waker);
    let mut future = Box::pin(future);
    loop {
        match Pin::new(&mut future).poll(&mut context) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}
