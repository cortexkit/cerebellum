use std::time::Duration;

use super::{
    wire::AccessError, Arc, CheckedAccess, Instant, Inventory, Published, Reader, WatchStamp,
};

const QUIET_LIST_DELAY: Duration = Duration::from_millis(400);

pub(super) enum Evidence {
    Current(Arc<Inventory>, CheckedAccess),
    Offline(Published),
}

impl Reader {
    pub(super) async fn ordinary_evidence(
        self: &Arc<Self>,
        stamp: WatchStamp,
        owner: &str,
        cutoff: Instant,
    ) -> Option<Evidence> {
        if !stamp.open() {
            let snapshot = self.get_snapshot(stamp, None).await?;
            return snapshot
                .inventory
                .as_ref()?
                .offline()
                .then_some(Evidence::Offline(snapshot));
        }

        let cached = {
            let snapshot = self.inventory.borrow();
            (snapshot.stamp == stamp)
                .then(|| snapshot.inventory.clone())
                .flatten()
                .filter(|inventory| !inventory.offline())
        };
        let mut live = Box::pin({
            let reader = Arc::clone(self);
            let owner = owner.to_owned();
            async move { reader.live_result(stamp, &owner, cutoff).await }
        });
        let mut answer = None;
        if cached.is_some() {
            // A quiet watch normally needs only fresh access. A slow or offline
            // hub can leave that watch open, so ask the local register for its list.
            tokio::select! {
                biased;
                result = &mut live => answer = Some(result),
                () = tokio::time::sleep(QUIET_LIST_DELAY) => {},
            }
            if answer
                .as_ref()
                .is_some_and(|result| !matches!(result, Err(AccessError::HubNotReady)))
            {
                return self
                    .finish_pair(stamp, owner, cutoff, cached, answer.and_then(Result::ok))
                    .await
                    .map(|(inventory, access)| Evidence::Current(inventory, access));
            }
        }

        let list = self.get_snapshot(stamp, cached.as_ref());
        tokio::pin!(list);
        let snapshot = tokio::select! {
            biased;
            result = &mut live, if answer.is_none() => {
                answer = Some(result);
                list.await
            },
            result = &mut list => result,
        };
        let offline = snapshot
            .as_ref()
            .is_some_and(|p| p.inventory.as_ref().is_some_and(|i| i.offline()));
        if offline {
            if answer.as_ref().is_some_and(Result::is_ok) {
                // A live answer cannot be paired with an offline list.
                return None;
            }
            if answer.is_none() {
                // The caller needn't wait, but a true in the live reply must
                // still take effect if the register answers before the cutoff.
                drop(tokio::spawn(live));
            }
            return snapshot.map(Evidence::Offline);
        }
        let result = match answer {
            Some(result) => result,
            None => live.await,
        };
        self.finish_pair(
            stamp,
            owner,
            cutoff,
            snapshot.and_then(|p| p.inventory),
            result.ok(),
        )
        .await
        .map(|(inventory, access)| Evidence::Current(inventory, access))
    }
}
