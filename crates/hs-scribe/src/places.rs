//! The places a converter backend has for papers, and who gets the next one.

use tokio::sync::{watch, AcquireError, Semaphore, SemaphorePermit};

/// The places of one backend. A free one goes to a paper somebody waits for
/// when there is one, whatever stood in line for it already.
pub struct Places {
    free: Semaphore,
    /// Papers somebody waits for that stand in line for a place.
    waited_for: watch::Sender<usize>,
}

/// A paper somebody waits for, as long as it stands in line.
struct InLine<'a>(&'a watch::Sender<usize>);

impl<'a> InLine<'a> {
    fn new(waited_for: &'a watch::Sender<usize>) -> Self {
        waited_for.send_modify(|papers| *papers += 1);
        Self(waited_for)
    }
}

impl Drop for InLine<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|papers| *papers -= 1);
    }
}

impl Places {
    pub fn new(places: usize) -> Self {
        Self {
            free: Semaphore::new(places),
            waited_for: watch::Sender::new(0),
        }
    }

    /// A place, held until it is dropped.
    pub async fn take(&self, somebody_waits: bool) -> Result<SemaphorePermit<'_>, AcquireError> {
        if somebody_waits {
            let _in_line = InLine::new(&self.waited_for);
            return self.free.acquire().await;
        }
        let mut waited_for = self.waited_for.subscribe();
        loop {
            // Fails only without a sender, and `self` holds it.
            let _ = waited_for.wait_for(|papers| *papers == 0).await;
            let place = self.free.acquire().await?;
            // The semaphore serves in turn, so a place may come to a paper
            // that stood here before the one somebody waits for: it hands
            // the place on.
            if *self.waited_for.borrow() == 0 {
                return Ok(place);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use super::*;

    /// Long enough for a task that can go on to have gone on.
    const SETTLED: Duration = Duration::from_millis(30);

    /// Stand in line as `name`, note the turn, and hold the place for good.
    fn stand_in_line(
        places: &Arc<Places>,
        turns: &Arc<Mutex<Vec<&'static str>>>,
        name: &'static str,
        somebody_waits: bool,
    ) -> tokio::task::JoinHandle<()> {
        let (places, turns) = (places.clone(), turns.clone());
        tokio::spawn(async move {
            let _place = places.take(somebody_waits).await.unwrap();
            turns.lock().unwrap().push(name);
            std::future::pending::<()>().await;
        })
    }

    #[tokio::test]
    async fn the_next_place_goes_to_the_paper_somebody_waits_for() {
        let places = Arc::new(Places::new(1));
        let turns = Arc::new(Mutex::new(Vec::new()));
        let held = places.take(false).await.unwrap();
        let mut in_line = Vec::new();
        for (name, somebody_waits) in [("first", false), ("second", false), ("asked", true)] {
            in_line.push(stand_in_line(&places, &turns, name, somebody_waits));
            tokio::time::sleep(SETTLED).await;
        }

        drop(held);
        tokio::time::sleep(SETTLED).await;

        assert_eq!(*turns.lock().unwrap(), ["asked"]);
        in_line.pop().unwrap().abort();
        tokio::time::sleep(SETTLED).await;
        assert_eq!(turns.lock().unwrap().len(), 2, "the line goes on after it");
    }

    #[tokio::test]
    async fn a_paper_given_up_while_it_stood_in_line_stops_nobody() {
        let places = Arc::new(Places::new(1));
        let turns = Arc::new(Mutex::new(Vec::new()));
        let held = places.take(false).await.unwrap();
        let asked = stand_in_line(&places, &turns, "asked", true);
        tokio::time::sleep(SETTLED).await;
        asked.abort();
        let _ordinary = stand_in_line(&places, &turns, "ordinary", false);
        tokio::time::sleep(SETTLED).await;

        drop(held);
        tokio::time::sleep(SETTLED).await;

        assert_eq!(*turns.lock().unwrap(), ["ordinary"]);
    }

    #[tokio::test]
    async fn no_more_papers_have_a_place_than_there_are() {
        let places = Arc::new(Places::new(2));
        let turns = Arc::new(Mutex::new(Vec::new()));
        for name in ["one", "two", "three", "four"] {
            stand_in_line(&places, &turns, name, name.len() == 3);
        }
        tokio::time::sleep(SETTLED).await;
        assert_eq!(turns.lock().unwrap().len(), 2);
    }
}
