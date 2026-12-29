//! The joined rooms as `serve` knows them, and which of them a client means when it names one by
//! its id, its address or its name.

use super::hub::Hub;
use crate::agent::proto::{self, Code, Refusal, RoomInfo};
use crate::matrix::{AgentCmd, MatrixCmd, RoomCategory, RoomSummary};

/// A joined room as the hub knows it.
pub(super) struct Known {
    pub(super) info: RoomInfo,
    /// Its main address (`#name:server`), if it has one.
    alias: Option<String>,
    /// Something in it is unread for the account, by its own count or the server's.
    #[cfg(test)]
    pub(super) unread: bool,
}

impl Hub {
    pub(super) fn on_rooms(&mut self, rooms: Vec<RoomSummary>) {
        let joined: Vec<Known> = rooms
            .into_iter()
            // An invitation is not a room of ours, and nothing here accepts one.
            .filter(|room| !matches!(room.category, RoomCategory::Invite | RoomCategory::Knock))
            // A room whose id cannot be handed out as it is cannot be named by
            // anyone: it is not listed and not reached. (An id is never cut.)
            .filter_map(|room| {
                let id = proto::clean_id(&room.id)?;
                Some((id, room))
            })
            .map(|(id, room)| Known {
                info: RoomInfo {
                    id,
                    name: proto::clean_line(&room.name, proto::MAX_NAME),
                    encrypted: room.encrypted,
                    direct: room.direct,
                },
                alias: room.alias,
                #[cfg(test)]
                unread: room.unread || room.server_notifications > 0,
            })
            .collect();
        self.rooms = Some(joined);
        // A watched room the account is no longer in has nothing more to say. (Not
        // judged before the first sync: the list may still be filling.)
        if self.caught_up {
            let gone: Vec<String> = self
                .watched
                .keys()
                .filter(|room_id| !self.is_joined(room_id))
                .cloned()
                .collect();
            for room_id in gone {
                if let Some(watch) = self.watched.remove(&room_id) {
                    watch.end(&Refusal::new(
                        Code::NotFound,
                        "the account is no longer in this room",
                    ));
                }
                self.matrix
                    .send(MatrixCmd::Agent(AgentCmd::Unwatch { room_id }));
            }
        }
        for (_, request) in std::mem::take(&mut self.waiting) {
            self.answer(request);
        }
    }

    fn is_joined(&self, room_id: &str) -> bool {
        self.rooms
            .iter()
            .flatten()
            .any(|known| known.info.id == room_id)
    }

    /// The id of the joined room that `room` names. The id of a joined room always
    /// means that room, whatever other rooms are called: nobody can take an id away
    /// by naming a room after it. In the same way, what has the form of an address
    /// (`#name:server`) is only ever the main address of a room, also when a room is
    /// named like that. Anything else (`#general` too) is the exact name of a room. If
    /// that fits several rooms, it is refused, and the refusal says nothing about them.
    pub(super) fn resolve(&self, room: &str) -> Result<String, Refusal> {
        let wanted = room.trim();
        let rooms = || self.rooms.iter().flatten();
        if let Some(known) = rooms().find(|known| known.info.id == wanted) {
            return Ok(known.info.id.clone());
        }
        // What looks like an id is only ever an id: a room named after the id of a
        // room that was left must not stand in for it.
        if wanted.starts_with('!') {
            return Err(Refusal::new(
                Code::NotFound,
                "no joined room has that id, name or address",
            ));
        }
        let address = matrix_sdk::ruma::RoomAliasId::parse(wanted).is_ok();
        let mut fitting = rooms().filter(|known| {
            if address {
                known.alias.as_deref() == Some(wanted)
            } else {
                known.info.name == wanted
            }
        });
        match (fitting.next(), fitting.next()) {
            (Some(known), None) => Ok(known.info.id.clone()),
            (Some(_), Some(_)) => Err(Refusal::new(
                Code::Ambiguous,
                "ambiguous: several joined rooms have that name or address; use the \
                 room's id",
            )),
            _ => Err(Refusal::new(
                Code::NotFound,
                "no joined room has that id, name or address",
            )),
        }
    }
}

#[cfg(test)]
mod tests;
