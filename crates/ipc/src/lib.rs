#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as imp;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as imp;

pub use imp::{Accepted, Listener, Stream, connect, detach, kill, pid_alive, terminate};

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    fn endpoint(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jk-ipc-{}-{name}", std::process::id()));
        if cfg!(windows) {
            std::path::PathBuf::from(format!(r"\\.\pipe\jk-ipc-test-{}-{name}", std::process::id()))
        } else {
            dir.join("s.sock")
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn round_trips_bytes_between_listener_and_client() {
        let path = endpoint("echo");
        let mut listener = Listener::bind(&path).expect("bind");
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let mut stream = listener.accept().await.expect("accept");
                let mut buffer = [0u8; 4];
                stream.read_exact(&mut buffer).await.expect("read");
                stream.write_all(&buffer).await.expect("write");
            }
        });
        for word in [b"ping", b"pong"] {
            let mut client = connect(&path).await.expect("connect");
            client.write_all(word).await.expect("send");
            let mut back = [0u8; 4];
            client.read_exact(&mut back).await.expect("receive");
            assert_eq!(&back, word);
        }
        server.await.expect("server");
    }

    #[tokio::test]
    async fn connecting_to_a_missing_endpoint_fails() {
        assert!(connect(&endpoint("absent")).await.is_err());
    }

    #[test]
    fn own_pid_is_alive_and_absurd_pid_is_not() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(0));
        assert!(!pid_alive(u32::MAX - 1));
    }
}
