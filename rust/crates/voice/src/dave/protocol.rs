//! Voice gateway handling for the DAVE group: participants (ops 11 and 13), the
//! external sender (25), proposals (27), commit and welcome (29, 30) and the
//! transition and epoch events (21, 22, 24). Sends 23, 26, 28 and 31.

use super::{Dave, DaveError, DaveGroup, Outcome, PROTOCOL_VERSION};
use aaacord_types::Id;
use aaacord_types::json::Json;
use serde_json::{Value, json};
use std::collections::HashSet;

/// A message the voice socket must send, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Send {
    /// Sent as one opcode byte followed by the payload.
    Binary {
        op: u8,
        payload: Vec<u8>,
    },
    Json {
        op: u8,
        d: Value,
    },
}

/// Participants and the external sender arrive before the group exists, so they are
/// kept here and replayed into it.
pub struct DaveProtocol {
    dave: Dave,
    group: Option<DaveGroup>,
    external: Option<Vec<u8>>,
    participants: HashSet<Id>,
    bad_commits: u8,
    /// Transitions we ignored or reset: the gateway may still execute each once.
    skipped: Vec<u16>,
}

fn transition_of(d: &Value) -> Result<u16, DaveError> {
    d.int("transition_id")
        .and_then(|v| u16::try_from(v).ok())
        .ok_or(DaveError::MissingTransition)
}

impl DaveProtocol {
    pub fn new(dave: Dave) -> Self {
        Self {
            dave,
            group: None,
            external: None,
            participants: HashSet::new(),
            bad_commits: 0,
            skipped: Vec::new(),
        }
    }

    fn skip(&mut self, transition: u16) {
        if self.skipped.len() >= 16 {
            self.skipped.remove(0);
        }
        self.skipped.push(transition);
    }

    pub fn group(&self) -> Option<&DaveGroup> {
        self.group.as_ref()
    }

    pub fn group_mut(&mut self) -> Option<&mut DaveGroup> {
        self.group.as_mut()
    }

    pub fn ready(&self) -> bool {
        self.group.as_ref().is_some_and(DaveGroup::ready)
    }

    /// Participants announced by the gateway, without self.
    pub fn participants(&self) -> usize {
        self.participants.len()
    }

    /// Creates the group once the gateway has assigned our SSRC.
    pub fn create(&mut self, channel: u64, self_id: &str, ssrc: u32) -> Result<(), DaveError> {
        let mut group = DaveGroup::new(&self.dave, channel, self_id, ssrc)?;
        if let Some(external) = &self.external {
            group.external_sender(external);
        }
        for id in &self.participants {
            group.member(id, true)?;
        }
        self.group = Some(group);
        Ok(())
    }

    /// The key package sent after the session description, and again on a reset.
    pub fn begin(&mut self) -> Result<Send, DaveError> {
        let payload = self.group.as_mut().ok_or(DaveError::Early)?.begin()?;
        Ok(Send::Binary { op: 26, payload })
    }

    pub fn join(&mut self, id: &str) -> Result<(), DaveError> {
        if id.is_empty() || self.participants.contains(id) {
            return Ok(());
        }
        if self.participants.len() >= 512 {
            return Err(DaveError::Participants);
        }
        self.participants.insert(id.into());
        match &mut self.group {
            Some(group) => group.member(id, true),
            None => Ok(()),
        }
    }

    pub fn leave(&mut self, id: &str) -> Result<(), DaveError> {
        self.participants.remove(id);
        match &mut self.group {
            Some(group) => group.member(id, false),
            None => Ok(()),
        }
    }

    /// Handles opcodes 25, 27, 29 and 30. `body` follows the opcode byte. Returns
    /// whether readiness or the privacy code may have changed.
    pub fn binary(&mut self, op: u8, body: &[u8], out: &mut Vec<Send>) -> Result<bool, DaveError> {
        if op == 25 {
            self.external = Some(body.to_vec());
            if let Some(group) = &mut self.group {
                group.external_sender(body);
            }
            return Ok(false);
        }
        let group = self.group.as_mut().ok_or(DaveError::Early)?;
        match op {
            27 => {
                let commit = group.propose(body)?;
                if !commit.is_empty() {
                    out.push(Send::Binary {
                        op: 28,
                        payload: commit,
                    });
                }
                Ok(false)
            }
            29 | 30 => {
                if body.len() <= 2 {
                    return Err(DaveError::MissingTransition);
                }
                let id = u16::from_be_bytes([body[0], body[1]]);
                match group.commit(id, op == 30, &body[2..])? {
                    Outcome::Invalid => {
                        self.bad_commits = self.bad_commits.saturating_add(1);
                        if self.bad_commits > 2 {
                            return Err(DaveError::Unverified);
                        }
                        let package = group.begin()?;
                        out.push(Send::Json {
                            op: 31,
                            d: json!({ "transition_id": id }),
                        });
                        out.push(Send::Binary {
                            op: 26,
                            payload: package,
                        });
                        self.skip(id);
                        Ok(true)
                    }
                    Outcome::Prepared => {
                        out.push(Send::Json {
                            op: 23,
                            d: json!({ "transition_id": id }),
                        });
                        Ok(false)
                    }
                    Outcome::Applied => {
                        self.bad_commits = 0;
                        Ok(true)
                    }
                    Outcome::Ignored => {
                        self.skip(id);
                        Ok(false)
                    }
                }
            }
            _ => Ok(false),
        }
    }

    /// Handles JSON opcodes 21, 22 and 24. Passthrough and downgrades are refused.
    pub fn json(&mut self, op: i64, d: &Value, out: &mut Vec<Send>) -> Result<bool, DaveError> {
        match op {
            21 => {
                if d.int("protocol_version") != Some(i64::from(PROTOCOL_VERSION)) {
                    return Err(DaveError::Downgrade);
                }
                let id = transition_of(d)?;
                // Transition 0 is initialisation or a sole-member reset and executes now.
                if id == 0 {
                    if let Some(group) = &mut self.group {
                        group.execute(0)?;
                    }
                    return Ok(true);
                }
                if let Some(group) = &mut self.group {
                    group.prepare(id);
                    if group.established() {
                        out.push(Send::Json {
                            op: 23,
                            d: json!({ "transition_id": id }),
                        });
                    }
                }
                Ok(false)
            }
            22 => {
                let group = self.group.as_mut().ok_or(DaveError::Early)?;
                let id = transition_of(d)?;
                let skipped = self.skipped.iter().position(|&t| t == id);
                let skipped = skipped.map(|at| self.skipped.remove(at)).is_some();
                match group.execute(id) {
                    Err(DaveError::Transition) if skipped => Ok(false),
                    result => {
                        result?;
                        self.bad_commits = 0;
                        Ok(true)
                    }
                }
            }
            24 => {
                if d.int("protocol_version") != Some(i64::from(PROTOCOL_VERSION)) {
                    return Err(DaveError::Version);
                }
                match d.bits("epoch").unwrap_or(0) {
                    0 => Err(DaveError::InvalidEpoch),
                    1 => {
                        out.push(self.begin()?);
                        Ok(true)
                    }
                    _ => Ok(false),
                }
            }
            _ => Ok(false),
        }
    }
}
