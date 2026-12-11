//! A QUIC datagram socket over one SOCKS5 UDP association (RFC 1928).
use anyhow::{Context as _, Result, bail, ensure};
use quinn::{
    AsyncUdpSocket, UdpPoller,
    udp::{RecvMeta, Transmit},
};
use std::{
    fmt,
    future::Future,
    io::{self, IoSliceMut},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, ReadBuf},
    net::{TcpStream, UdpSocket},
};

pub(crate) struct Association {
    control: TcpStream,
    udp: Arc<UdpSocket>,
    peer: SocketAddr,
    header: Vec<u8>,
    send_buf: Mutex<Vec<u8>>,
    recv_buf: Mutex<Vec<u8>>,
}
impl fmt::Debug for Association {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SOCKS5 UDP association")
    }
}
fn header(peer: SocketAddr) -> Vec<u8> {
    let mut bytes = vec![0, 0, 0];
    match peer.ip() {
        IpAddr::V4(ip) => {
            bytes.push(1);
            bytes.extend(ip.octets());
        }
        IpAddr::V6(ip) => {
            bytes.push(4);
            bytes.extend(ip.octets());
        }
    }
    bytes.extend(peer.port().to_be_bytes());
    bytes
}
impl Association {
    pub async fn open(proxy: &str, peer: SocketAddr) -> Result<Self> {
        let mut control = TcpStream::connect(proxy)
            .await
            .context("connecting to SOCKS5 proxy")?;
        control.write_all(&[5, 1, 0]).await?;
        let mut method = [0; 2];
        control.read_exact(&mut method).await?;
        ensure!(
            method == [5, 0],
            "proxy must accept SOCKS5 without authentication"
        );
        control.write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0]).await?;
        let mut reply = [0; 4];
        control.read_exact(&mut reply).await?;
        ensure!(
            reply[..3] == [5, 0, 0],
            "SOCKS5 UDP ASSOCIATE rejected (reply {})",
            reply[1]
        );
        let ip: IpAddr = match reply[3] {
            1 => IpAddr::V4(Ipv4Addr::from(control.read_u32().await?)),
            4 => IpAddr::V6(Ipv6Addr::from(control.read_u128().await?)),
            3 => {
                let mut name = vec![0; control.read_u8().await? as usize];
                control.read_exact(&mut name).await?;
                tokio::net::lookup_host((std::str::from_utf8(&name)?, 0))
                    .await?
                    .next()
                    .context("cannot resolve SOCKS5 UDP relay")?
                    .ip()
            }
            _ => bail!("invalid SOCKS5 UDP relay address"),
        };
        let port = control.read_u16().await?;
        ensure!(port != 0, "SOCKS5 proxy returned an empty UDP relay port");
        let ip = if ip.is_unspecified() {
            control.peer_addr()?.ip()
        } else {
            ip
        };
        let any: SocketAddr = if ip.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = crate::udp::bind(any, false)?;
        socket.set_nonblocking(true)?;
        let udp = UdpSocket::from_std(socket)?;
        udp.connect(SocketAddr::new(ip, port)).await?;
        Ok(Self {
            control,
            udp: Arc::new(udp),
            peer,
            header: header(peer),
            send_buf: Mutex::new(Vec::new()),
            recv_buf: Mutex::new(vec![0; 65536]),
        })
    }
}

type Writable = Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>;
struct Poller {
    udp: Arc<UdpSocket>,
    wait: Option<Writable>,
}
impl fmt::Debug for Poller {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SOCKS5 writable poller")
    }
}
impl UdpPoller for Poller {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.wait.is_none() {
            let udp = self.udp.clone();
            self.wait = Some(Box::pin(async move { udp.writable().await }));
        }
        let result = ready!(self.wait.as_mut().unwrap().as_mut().poll(cx));
        self.wait = None;
        Poll::Ready(result)
    }
}
impl AsyncUdpSocket for Association {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Poller {
            udp: self.udp.clone(),
            wait: None,
        })
    }
    fn local_addr(&self) -> io::Result<SocketAddr> {
        let port = self.udp.local_addr()?.port();
        Ok(if self.peer.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, port).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, port).into()
        })
    }
    fn try_send(&self, t: &Transmit) -> io::Result<()> {
        // Quinn may represent an IPv4 destination as an IPv4-mapped IPv6 address.
        if t.destination.ip().to_canonical() != self.peer.ip().to_canonical()
            || t.destination.port() != self.peer.port()
        {
            return Err(io::Error::other(
                "UDP association only routes to the configured Airhand relay",
            ));
        }
        let mut buf = self.send_buf.lock().unwrap();
        buf.clear();
        buf.extend_from_slice(&self.header);
        buf.extend_from_slice(t.contents);
        self.udp.try_send(&buf).map(|_| ())
    }
    fn poll_recv(
        &self,
        cx: &mut Context<'_>,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        // The association expires when its control connection closes.
        let mut probe = [0];
        if let Poll::Ready(r) = self.control.poll_peek(cx, &mut ReadBuf::new(&mut probe)) {
            r?;
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "SOCKS5 association closed",
            )));
        }
        let mut raw = self.recv_buf.lock().unwrap();
        for _ in 0..32 {
            let mut buf = ReadBuf::new(&mut raw);
            ready!(self.udp.poll_recv(cx, &mut buf))?;
            // Accept only unfragmented datagrams from the configured remote endpoint.
            if let Some(payload) = buf.filled().strip_prefix(self.header.as_slice()) {
                if payload.is_empty() || payload.len() > bufs[0].len() {
                    continue;
                }
                bufs[0][..payload.len()].copy_from_slice(payload);
                meta[0] = RecvMeta {
                    addr: self.peer,
                    len: payload.len(),
                    stride: payload.len(),
                    ecn: None,
                    dst_ip: None,
                };
                return Poll::Ready(Ok(1));
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

#[cfg(test)]
#[path = "socks_tests.rs"]
mod tests;
