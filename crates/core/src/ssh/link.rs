//! How good the network to the server is: the time to it and back, and how much gets lost.

use std::{
    collections::VecDeque,
    ffi::c_void,
    net::{IpAddr, SocketAddr},
    os::windows::io::{AsRawSocket as _, OwnedSocket},
    sync::Arc,
    time::{Duration, Instant},
};

use russh::client::{Handle, Handler};
use windows::Win32::{
    NetworkManagement::IpHelper::{
        ICMP_ECHO_REPLY, ICMPV6_ECHO_REPLY_LH, Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho,
    },
    Networking::WinSock::{SIO_TCP_INFO, SOCKADDR_IN6, SOCKET, TCP_INFO_v0, WSAIoctl},
};

use super::{Event, Events};

const EVERY: Duration = Duration::from_secs(2);
const PATIENCE: Duration = Duration::from_secs(1);
/// How many measurements the loss is about: the last two minutes.
const KEPT: usize = 60;
/// A server that has not answered this many pings never will.
const TRIES: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Link {
    /// Milliseconds there and back.
    pub ping: Option<u32>,
    /// Percent, rounded up so that a little is not shown as none.
    pub loss: Option<u8>,
}

/// Something sent, and how much of it was lost.
type Sample = (u64, u64);

#[derive(Default)]
struct History {
    pings: VecDeque<Sample>,
    /// What the connection itself had to send again, for servers that do not answer pings.
    resent: VecDeque<Sample>,
    totals: Sample,
    answered: bool,
}

fn push(list: &mut VecDeque<Sample>, sample: Sample) {
    if list.len() == KEPT {
        list.pop_front();
    }
    list.push_back(sample);
}

fn loss(list: &VecDeque<Sample>) -> Option<u8> {
    let (sent, lost) = list.iter().fold((0, 0), |sum, s| (sum.0 + s.0, sum.1 + s.1));
    (sent > 0).then(|| (lost * 100).div_ceil(sent).min(100) as u8)
}

impl History {
    /// Whether pings are worth sending.
    fn pings_work(&self) -> bool {
        self.answered || self.pings.len() < TRIES
    }

    fn ping(&mut self, answered: bool) {
        self.answered |= answered;
        push(&mut self.pings, (1, (!answered).into()));
    }

    /// Takes the bytes sent and sent again since the connection began.
    fn sent(&mut self, totals: Sample) {
        push(&mut self.resent, (totals.0.saturating_sub(self.totals.0), totals.1.saturating_sub(self.totals.1)));
        self.totals = totals;
    }

    fn loss(&self) -> Option<u8> {
        loss(if self.answered { &self.pings } else { &self.resent })
    }
}

/// Measures until stopped, and reports each change. Without `server` there is a proxy in
/// between, and only the connection itself can tell anything.
pub(super) async fn watch<H: Handler>(socket: OwnedSocket, server: Option<SocketAddr>, handle: Arc<Handle<H>>, events: Events) {
    let mut history = History::default();
    let mut link = Link::default();
    let mut shown = link;
    let mut timer = tokio::time::interval(EVERY);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        timer.tick().await;
        if let Some(server) = server.filter(|_| history.pings_work()) {
            let answer = tokio::task::spawn_blocking(move || ping(server)).await.unwrap_or_default();
            history.ping(answer.is_some());
            link.ping = answer.or(link.ping);
        }
        if !history.answered {
            let start = Instant::now();
            // Every SSH server answers this, if only to say that it does not know it.
            if let Ok(Ok(())) = tokio::time::timeout(EVERY, handle.send_ping()).await {
                link.ping = Some(start.elapsed().as_millis() as u32);
            }
        }
        if let Some(totals) = sent(&socket) {
            history.sent(totals);
        }
        link.loss = history.loss();
        if link != shown {
            shown = link;
            if events.send(Event::Link(link)).await.is_err() {
                return;
            }
        }
    }
}

/// Sends one ping and waits for the answer. Gives the milliseconds it took.
fn ping(server: SocketAddr) -> Option<u32> {
    let data = [0u8; 32];
    // Room for either kind of answer with the data, in the alignment they need.
    let mut answer = [0u64; 32];
    let (room, timeout) = (size_of_val(&answer) as u32, PATIENCE.as_millis() as u32);
    // SAFETY: the calls wait, so everything they point to outlives them. `answer` is large and
    // aligned enough for one reply of its kind, which is only read when there is one.
    unsafe {
        let (status, time) = match server.ip().to_canonical() {
            IpAddr::V4(ip) => {
                let icmp = IcmpCreateFile().ok()?;
                let to = u32::from_ne_bytes(ip.octets());
                let n = IcmpSendEcho(icmp, to, data.as_ptr().cast(), data.len() as u16, None, answer.as_mut_ptr().cast(), room, timeout);
                let _ = IcmpCloseHandle(icmp);
                let reply = &*answer.as_ptr().cast::<ICMP_ECHO_REPLY>();
                (n > 0).then_some((reply.Status, reply.RoundTripTime))?
            }
            IpAddr::V6(_) => {
                let SocketAddr::V6(to) = server else { return None };
                let icmp = Icmp6CreateFile().ok()?;
                let (from, to) = (SOCKADDR_IN6 { sin6_family: windows::Win32::Networking::WinSock::AF_INET6, ..Default::default() }, SOCKADDR_IN6::from(to));
                let n = Icmp6SendEcho2(
                    icmp, None, None, None, &from, &to, data.as_ptr().cast(), data.len() as u16, None,
                    answer.as_mut_ptr().cast(), room, timeout,
                );
                let _ = IcmpCloseHandle(icmp);
                let reply = &*answer.as_ptr().cast::<ICMPV6_ECHO_REPLY_LH>();
                (n > 0).then_some((reply.Status, reply.RoundTripTime))?
            }
        };
        (status == 0).then_some(time)
    }
}

/// The bytes sent, and sent again, since the connection began. Windows 10 1703 or later.
fn sent(socket: &OwnedSocket) -> Option<Sample> {
    let version = 0u32;
    let mut info = TCP_INFO_v0::default();
    let mut size = 0;
    // SAFETY: the socket is open, and both buffers have the sizes given and outlive the call.
    let result = unsafe {
        WSAIoctl(
            SOCKET(socket.as_raw_socket() as usize),
            SIO_TCP_INFO,
            Some((&raw const version).cast::<c_void>()),
            size_of::<u32>() as u32,
            Some((&raw mut info).cast::<c_void>()),
            size_of::<TCP_INFO_v0>() as u32,
            &mut size,
            None,
            None,
        )
    };
    (result == 0).then_some((info.BytesOut, info.BytesRetrans.into()))
}

#[cfg(test)]
mod tests {
    use std::{io::Write as _, net::{TcpListener, TcpStream}};

    use super::*;

    #[test]
    fn this_pc_answers() {
        assert!(ping("127.0.0.1:1".parse().unwrap()).is_some());
        assert!(ping("[::1]:1".parse().unwrap()).is_some());
        assert!(ping("[::ffff:127.0.0.1]:1".parse().unwrap()).is_some());
        // Reserved for documentation, so nobody has it.
        assert_eq!(ping("192.0.2.1:1".parse().unwrap()), None);
    }

    #[test]
    fn bytes_are_counted() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        socket.write_all(&[0; 500]).unwrap();
        assert_eq!(sent(&socket.into()), Some((500, 0)));
    }

    #[test]
    fn loss_is_about_the_latest_pings() {
        let mut h = History::default();
        assert_eq!(h.loss(), None);
        h.ping(true);
        assert_eq!(h.loss(), Some(0));
        h.ping(false);
        assert_eq!(h.loss(), Some(50));
        (0..KEPT).for_each(|_| h.ping(true));
        assert_eq!(h.loss(), Some(0));
        h.ping(false);
        assert_eq!(h.loss(), Some(2));
        (0..KEPT).for_each(|_| h.ping(false));
        assert_eq!(h.loss(), Some(100));
        assert!(h.pings_work());
    }

    #[test]
    fn without_answers_the_connection_tells() {
        let mut h = History::default();
        for i in 1..=TRIES as u64 {
            assert!(h.pings_work());
            h.ping(false);
            h.sent((i * 1000, 0));
        }
        assert!(!h.pings_work());
        assert_eq!(h.loss(), Some(0));
        h.sent((4000, 1));
        assert_eq!(h.loss(), Some(1));
        h.sent((5000, 1000));
        assert_eq!(h.loss(), Some(20));
    }
}
