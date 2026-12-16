//! One irreversible bit on the selected seed per capture. The read
//! path never changes the bit or assigns a publication sequence.
use super::*;
use oss_blob::{BlobError, BlobResult, branch::live::CutStep};
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

pub(super) const BEGIN: u8 = 4;
const ARM: u8 = 5;
pub(super) const READ: u8 = 6;
const FLIP: u8 = 7;
const REPORT: u8 = 8;
const FINISH: u8 = 9;
type Id = [u8; 16];
#[derive(Default)]
pub(super) struct Decision(Mutex<Option<(Id, bool)>>);

impl Decision {
    fn read(&self, id: Id) -> Option<bool> {
        self.0
            .lock()
            .ok()?
            .filter(|(k, _)| *k == id)
            .map(|(_, b)| b)
    }
    fn set(&self, id: Id, flip: bool) -> Result<(), RemoteException> {
        let mut d = self.0.lock().map_err(|_| unavailable())?;
        if flip {
            if *d != Some((id, false)) {
                return Err(unavailable());
            }
        } else if d.is_some_and(|(k, _)| k == id) {
            return Err(unavailable());
        }
        *d = Some((id, flip));
        Ok(())
    }
}

impl Peer {
    pub(super) fn global(&self, msg: &[u8]) -> Result<Vec<u8>, RemoteException> {
        if msg.len() < 17 || msg.len() > 17 + MAX_LEASE_BYTES {
            return Err(unavailable());
        }
        let id: Id = msg[1..17].try_into().map_err(|_| unavailable())?;
        // ALLOC: echoed command, nonce, bounded seed lease and at most WIDE receipt pairs.
        let mut out = msg.to_vec();
        match msg[0] {
            BEGIN | FLIP if msg.len() == 17 => self.decision.set(id, msg[0] == FLIP)?,
            READ if msg.len() == 25 => {
                out.push(u8::from(self.decision.read(id).ok_or_else(unavailable)?))
            }
            ARM => {
                let lease = NodeLease::parse(&msg[17..]).map_err(|_| unavailable())?;
                let local = self.decision.clone();
                let wire = Arc::downgrade(&self.wire);
                // Echo a distinct challenge for every read within this round.
                let challenge = AtomicU64::new(0);
                // ALLOC: one temporary reader for this source, released on finish or timeout.
                let read = Arc::new(move || {
                    if let Some(bit) = local.read(id) {
                        return Some(bit);
                    }
                    let mut req = [READ; 25];
                    req[1..17].copy_from_slice(&id);
                    req[17..]
                        .copy_from_slice(&challenge.fetch_add(1, Ordering::Relaxed).to_le_bytes());
                    let reply = wire.upgrade()?.call(&lease, &req).ok()?;
                    match reply.get(25..)? {
                        [0] => Some(false),
                        [1] => Some(true),
                        _ => None,
                    }
                });
                out.extend(self.source.arm_cut(id, read).map_err(|_| unavailable())?);
            }
            REPORT if msg.len() == 17 => {
                out.extend(self.source.cut_report(id).map_err(|_| unavailable())?)
            }
            FINISH if msg.len() == 17 => self.source.finish_cut(id),
            _ => return Err(unavailable()),
        }
        Ok(out)
    }
}

impl Fleet {
    pub(in crate::boot) fn global(
        &self,
        step: CutStep,
        id: Id,
        answer: &mut dyn FnMut(&[u8]),
    ) -> BlobResult<()> {
        let seed = self.peers.first().ok_or(BlobError::Unavailable)?;
        let mut command = [BEGIN; 17];
        command[1..].copy_from_slice(&id);
        if matches!(step, CutStep::Arm | CutStep::Flip) {
            if step == CutStep::Flip {
                command[0] = FLIP;
            }
            let reply = self
                .wire
                .call(seed, &command)
                .map_err(|_| BlobError::Unavailable)?;
            if reply != command {
                return Err(BlobError::Unavailable);
            }
            if step == CutStep::Flip {
                return Ok(());
            }
        }
        // ALLOC: one bounded command per fanout.
        let mut msg = command.to_vec();
        msg[0] = match step {
            CutStep::Arm => {
                let mut buf = [0; MAX_LEASE_BYTES];
                let n = seed.write(&mut buf).map_err(|_| BlobError::Unavailable)?;
                msg.extend_from_slice(&buf[..n]);
                ARM
            }
            CutStep::Report => REPORT,
            CutStep::Finish => FINISH,
            CutStep::Flip => return Err(BlobError::Unavailable),
        };
        self.exchange(&msg, &mut |response| {
            if let Some(body) = response.strip_prefix(msg.as_slice()) {
                answer(body)
            }
        });
        Ok(())
    }
}
