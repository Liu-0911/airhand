use super::*;
use crate::direct::tls::{Cert, SERVER_NAME, client_config, server_config};
use tokio::net::TcpListener;
use tokio::time::{Duration, timeout};

// Check actual QUIC handshake, certificate pinning and bidirectional stream traffic. The
// server must see the test proxy's UDP port, not a direct packet from the controller.
#[tokio::test]
async fn quic_stream_through_socks5_udp() {
    timeout(Duration::from_secs(10), async {
        let local: SocketAddr = (Ipv4Addr::LOCALHOST, 0).into();
        let cert = Cert::generate().unwrap();
        let endpoint = quinn::Endpoint::server(server_config(&cert).unwrap(), local).unwrap();
        let remote = endpoint.local_addr().unwrap();
        let tcp = TcpListener::bind(local).await.unwrap();
        let proxy = tcp.local_addr().unwrap();
        let udp = UdpSocket::bind(local).await.unwrap();
        let udp_addr = udp.local_addr().unwrap();
        let mock = tokio::spawn(async move {
            let (mut control, _) = tcp.accept().await.unwrap();
            let mut greeting = [0; 3];
            control.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting, [5, 1, 0]);
            control.write_all(&[5, 0]).await.unwrap();
            let mut request = [0; 10];
            control.read_exact(&mut request).await.unwrap();
            assert_eq!(request, [5, 3, 0, 1, 0, 0, 0, 0, 0, 0]);
            let mut reply = vec![5, 0, 0, 1, 0, 0, 0, 0];
            reply.extend(udp_addr.port().to_be_bytes());
            control.write_all(&reply).await.unwrap();
            let prefix = header(remote);
            let mut buf = vec![0; 65536];
            let mut client = None;
            loop {
                let (len, from) = udp.recv_from(&mut buf).await.unwrap();
                if from == remote {
                    let mut packet = prefix.clone();
                    packet.extend_from_slice(&buf[..len]);
                    udp.send_to(&packet, client.unwrap()).await.unwrap();
                } else {
                    client = Some(from);
                    let packet = buf[..len].strip_prefix(prefix.as_slice()).unwrap();
                    udp.send_to(packet, remote).await.unwrap();
                }
            }
        });
        let socket = Association::open(&proxy.to_string(), remote).await.unwrap();
        let client = quinn::Endpoint::new_with_abstract_socket(
            Default::default(),
            None,
            Arc::new(socket),
            quinn::default_runtime().unwrap(),
        )
        .unwrap();
        let config = client_config(&Cert::generate().unwrap(), cert.fingerprint).unwrap();
        let (c, s) = tokio::join!(
            client.connect_with(config, remote, SERVER_NAME).unwrap(),
            async { endpoint.accept().await.unwrap().await }
        );
        let (c, s) = (c.unwrap(), s.unwrap());
        assert_eq!(s.remote_address(), udp_addr);
        let mut tx = c.open_uni().await.unwrap();
        tx.write_all(b"remote").await.unwrap();
        tx.finish().unwrap();
        let mut received = s.accept_uni().await.unwrap();
        assert_eq!(received.read_to_end(32).await.unwrap(), b"remote");
        let mut tx = s.open_uni().await.unwrap();
        tx.write_all(b"reply").await.unwrap();
        tx.finish().unwrap();
        let mut rx = c.accept_uni().await.unwrap();
        assert_eq!(rx.read_to_end(32).await.unwrap(), b"reply");
        mock.abort();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn refuses_proxy_without_udp_associate() {
    let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let proxy = tcp.local_addr().unwrap();
    let reject = tokio::spawn(async move {
        let (mut ctrl, _) = tcp.accept().await.unwrap();
        ctrl.read_exact(&mut [0; 3]).await.unwrap();
        ctrl.write_all(&[5, 0]).await.unwrap();
        ctrl.read_exact(&mut [0; 10]).await.unwrap();
        ctrl.write_all(&[5, 7, 0, 1]).await.unwrap();
    });
    let err = Association::open(&proxy.to_string(), proxy)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("UDP ASSOCIATE rejected"));
    reject.await.unwrap();
}
