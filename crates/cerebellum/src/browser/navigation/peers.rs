use super::*;
use crate::browser::document_network::{
    address_is_public, frame_site, peer_address, DocumentNetwork,
};

impl<IO: CdpPipeIo> CdpNavigationDriver<IO> {
    /// How often an embedded page of the local network has loaded in this tab. A page can
    /// show one for a moment and remove it, so a list of the frames that are there now
    /// doesn't tell what a picture has caught, but a change of this number does.
    pub fn local_frames_seen(&self) -> u64 {
        self.local_frames_seen
    }

    /// How many embedded frames have got a session of their own since the frames were last
    /// listed. Only that list asks for a session's events, so what such a frame loads until
    /// then is in no count.
    pub fn unheard_frames(&self) -> u64 {
        self.unheard_frames
    }

    fn count_local_frame(&mut self, frame: &str, site: &str, network: DocumentNetwork) {
        let main = self
            .attachment
            .as_ref()
            .is_some_and(|attachment| attachment.target_id == frame);
        if !main && network.is_local(site) {
            self.local_frames_seen = self.local_frames_seen.saturating_add(1);
        }
    }

    /// A frame can also show a document that no response was seen for.
    fn observe_frame_commit(&mut self, session: &str, params: &Map<String, Value>) {
        let Some(frame) = params.get("frame") else {
            return;
        };
        let text = |key: &str| frame.get(key).and_then(Value::as_str).unwrap_or_default();
        let site = frame_site(text("securityOrigin"), text("url"));
        let network = self.document_network(session, text("id"), text("loaderId"), &site);
        self.count_local_frame(text("id"), &site, network);
    }

    /// Observe even between explicit navigation operations: a renderer can
    /// replace either the page or an embedded document on its own.
    pub(super) fn observe_document_peer(&mut self, event: &CdpEvent) {
        let Some(session) = event.session_id.as_deref().filter(|session| {
            self.attachment
                .as_ref()
                .is_some_and(|a| a.session_id == *session)
                || self.frame_sessions.values().any(|s| s == *session)
        }) else {
            return;
        };
        if event.method == "Page.frameNavigated" {
            if let Some(params) = &event.params {
                self.observe_frame_commit(session, params);
            }
            return;
        }
        if event.method != "Network.responseReceived" {
            return;
        }
        let Some(params) = event
            .params
            .as_ref()
            .filter(|p| p.get("type").and_then(Value::as_str) == Some("Document"))
        else {
            return;
        };
        let (Some(frame), Some(loader), Some(response)) = (
            params.get("frameId").and_then(Value::as_str),
            params
                .get("loaderId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
            params.get("response"),
        ) else {
            return;
        };
        let address = response
            .get("remoteIPAddress")
            .and_then(Value::as_str)
            .and_then(peer_address);
        let origin = response
            .get("url")
            .and_then(Value::as_str)
            .and_then(classification::canonical_origin_from_url);
        let network = DocumentNetwork {
            remote_ip_address: address,
            private_origin_seen: origin
                .as_ref()
                .is_some_and(|origin| self.private_peer_origins.contains(origin)),
        };
        self.count_local_frame(frame, origin.as_deref().unwrap_or_default(), network);
        let Some(address) = address else {
            return;
        };
        self.document_peers
            .retain(|(_, known_frame, known_loader), _| {
                known_frame != frame || known_loader != loader
            });
        self.document_peers
            .insert((session.into(), frame.into(), loader.into()), address);
        if !address_is_public(address) {
            self.private_peer_origins.extend(origin);
        }
    }

    pub(super) fn document_network(
        &self,
        session: &str,
        frame: &str,
        loader: &str,
        origin: &str,
    ) -> DocumentNetwork {
        let lookup = |session: &str| {
            self.document_peers
                .get(&(session.into(), frame.into(), loader.into()))
                .copied()
        };
        DocumentNetwork {
            // A document can receive its response before moving to another
            // renderer. Frame and loader identity survive that session change;
            // each response came from the main page or an attached iframe session.
            remote_ip_address: lookup(session).or_else(|| {
                self.document_peers
                    .iter()
                    .find_map(|((_, known_frame, known_loader), address)| {
                        (known_frame == frame && known_loader == loader).then_some(*address)
                    })
            }),
            private_origin_seen: classification::canonical_origin_from_url(origin)
                .is_some_and(|origin| self.private_peer_origins.contains(&origin)),
        }
    }
}

#[cfg(test)]
#[path = "peers_tests.rs"]
mod tests;
