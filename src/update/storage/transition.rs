//! A second upgrade cannot replace the rollback image until the new
//! candidate is confirmed. Keep it in the existing staging file meanwhile.
use super::*;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Transition {
    /// The ledger still selects B and permits rollback to A. C is staged.
    StagedTrial,
    /// C and B are now the committed pair. C can move into A's retired slot.
    Promoting,
}

impl State {
    pub(super) fn valid_placement(&self) -> bool {
        if self.previous.iter().chain(self.trial.iter()).any(|item| {
            item.secondary == self.current.secondary || item.digest == self.current.digest
        }) {
            return false;
        }
        match self.transition {
            None => self.previous.is_none() || self.trial.is_none(),
            Some(Transition::StagedTrial) => {
                self.failure.is_none()
                    && self
                        .previous
                        .zip(self.trial)
                        .is_some_and(|(a, c)| a.digest != c.digest)
            }
            Some(Transition::Promoting) => {
                self.previous.is_some()
                    && self.trial.is_none()
                    && self.failure.is_none()
                    && self.floor.is_some()
            }
        }
    }
}

impl Slots {
    pub(super) fn publish(&mut self, next: State) -> Result<()> {
        // A failed write can straddle an atomic rename. Reopen before
        // selecting any image if durability was uncertain.
        self.uncertain = true;
        next.persist(&self.disk)?;
        self.state = next;
        self.uncertain = false;
        Ok(())
    }

    pub(super) fn confirmed_location(&self) -> Result<(Image, bool)> {
        self.ensure_state()?;
        let promoting = self.state.transition == Some(Transition::Promoting);
        let staged = promoting && self.disk.staged()?;
        let record = self.state.current;
        // Only a committed promotion can authorize either location. Both
        // must match the very same pinned, signed manifest and image.
        let name = if staged { NEXT } else { record.name() };
        let image = record.verify_at(&self.disk, &self.trust, name)?;
        if image.release.build > self.state.highest
            || promoting
                && (image.release.build != self.state.highest
                    || Some(image.release.version) != self.state.floor)
        {
            return Err(Error::Storage);
        }
        Ok((image, staged))
    }

    pub(super) fn trial_image(&self, record: Record) -> Result<Image> {
        let name = if self.state.transition == Some(Transition::StagedTrial) {
            NEXT
        } else {
            record.name()
        };
        record.verify_at(&self.disk, &self.trust, name)
    }

    pub(super) fn finish_promotion(&mut self) -> Result<()> {
        if self.state.transition != Some(Transition::Promoting) {
            return Ok(());
        }
        let (_, staged) = self.confirmed_location()?;
        self.uncertain = true;
        if staged {
            self.disk.rename(NEXT, self.state.current.name())?;
        } else {
            self.disk.sync_directory()?;
        }
        self.publish(State {
            transition: None,
            ..self.state
        })
    }

    // Opening and selecting the last known good image never require writes.
    // Resolve an interrupted transition before reusing its staging name.
    pub(super) fn prepare_stage(&mut self) -> Result<()> {
        if self.state.transition.is_some() {
            self.disk.prepare_space(0)?;
            self.finish_promotion()?;
        }
        if self.state.trial.is_some() {
            self.publish(State {
                trial: None,
                transition: None,
                failure: Some(Failure::Interrupted),
                ..self.state
            })?;
        }
        Ok(())
    }
}
