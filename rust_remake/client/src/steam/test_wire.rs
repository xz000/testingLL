use net::{Peer, Transport};
use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    io,
    rc::Rc,
};

pub(crate) type Mailbox = Rc<RefCell<HashMap<Peer, VecDeque<(Peer, Vec<u8>)>>>>;

pub(crate) struct MemoryTransport {
    pub(crate) peer: Peer,
    pub(crate) mail: Mailbox,
}

impl Transport for MemoryTransport {
    fn send_to(&mut self, bytes: &[u8], peer: &Peer) -> io::Result<usize> {
        self.mail
            .borrow_mut()
            .entry(*peer)
            .or_default()
            .push_back((self.peer, bytes.to_vec()));
        Ok(bytes.len())
    }
    fn recv_from(&mut self, bytes: &mut [u8]) -> io::Result<Option<(usize, Peer)>> {
        let mut mail = self.mail.borrow_mut();
        Ok(mail
            .entry(self.peer)
            .or_default()
            .pop_front()
            .map(|(from, packet)| {
                bytes[..packet.len()].copy_from_slice(&packet);
                (packet.len(), from)
            }))
    }
    fn local(&self) -> Peer {
        self.peer
    }
}
