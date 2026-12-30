//! Those who follow: each is handed the lines of its owner as they are stored. One that reads too
//! slowly misses lines and is told how many, and holds up nobody.

use std::collections::HashSet;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::Bytes;
use hyper::body::{Body, Frame};
use serde_json::json;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::query::{now, shown, Asked};
use crate::server::shape;
use crate::store::{About, Line, Owner};

/// The most followers of one owner, and of all together.
const EACH: usize = 10;
const ALL: usize = 100;
/// The most lines that wait for one follower.
pub const WAITING: usize = 1000;
/// How often an empty line shows that the connection lives.
const BEAT: Duration = Duration::from_secs(15);

#[derive(Default)]
pub struct Followers(Mutex<Vec<Follower>>);

struct Follower {
    owner: Owner,
    lines: mpsc::Sender<Arc<(About, Line)>>,
    missed: Arc<AtomicU64>,
}

/// What one follower is handed. Dropping it makes room for another.
pub struct Following {
    pub lines: mpsc::Receiver<Arc<(About, Line)>>,
    missed: Arc<AtomicU64>,
}

impl Following {
    /// How many lines there was no room for, since this was last asked.
    pub fn missed(&self) -> u64 {
        self.missed.swap(0, Ordering::Relaxed)
    }
}

impl Followers {
    fn all(&self) -> MutexGuard<'_, Vec<Follower>> {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|follower| !follower.lines.is_closed());
        all
    }

    /// `None` if there are too many already.
    pub fn follow(&self, owner: &Owner) -> Option<Following> {
        let mut all = self.all();
        let own = all.iter().filter(|one| one.owner == *owner).count();
        if own >= EACH || all.len() >= ALL {
            return None;
        }
        let (sender, lines) = mpsc::channel(WAITING);
        let missed = Arc::default();
        all.push(Follower {
            owner: owner.clone(),
            lines: sender,
            missed: Arc::clone(&missed),
        });
        Some(Following { lines, missed })
    }

    /// Hands on lines that were just stored.
    pub fn hand_on(&self, owner: &Owner, lines: Vec<(About, Line)>) {
        let all = self.all();
        let own: Vec<_> = all.iter().filter(|one| one.owner == *owner).collect();
        if own.is_empty() {
            return;
        }
        for line in lines {
            let line = Arc::new(line);
            for follower in &own {
                if follower.lines.try_send(line.clone()).is_err() {
                    follower.missed.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }

    pub fn count(&self) -> usize {
        self.all().len()
    }
}

/// The body of an answer that goes on until nothing more is put into it.
pub struct Stream(pub mpsc::Receiver<Bytes>);

impl Body for Stream {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let next = self.0.poll_recv(context);
        next.map(|bytes| bytes.map(|bytes| Ok(Frame::data(bytes))))
    }
}

/// One answer to a follower.
pub struct Follow {
    pub following: Following,
    pub asked: Asked,
    /// What the store had.
    pub found: Vec<(About, Line)>,
    pub to: mpsc::Sender<Bytes>,
}

impl Follow {
    /// Sends what the store had, and then what comes, until the follower leaves, loses the
    /// permission to read something that it was given, or the server stops.
    pub async fn run(self, may_read: impl Fn(&str) -> bool, mut stopping: watch::Receiver<bool>) {
        let Self {
            mut following,
            asked,
            found,
            to,
        } = self;
        // A line may be both in the store and handed on.
        let sent: HashSet<_> = found
            .iter()
            .map(|(_, line)| (line.run, line.number))
            .collect();
        let mut given: HashSet<About> = found.iter().map(|(about, _)| about.clone()).collect();
        let mut chunk: String = found
            .iter()
            .map(|(about, line)| format!("{}\n", shape(about, line)))
            .collect();
        let mut beat = tokio::time::interval_at(Instant::now() + BEAT, BEAT);
        loop {
            if !chunk.is_empty() {
                let bytes = Bytes::from(std::mem::take(&mut chunk));
                tokio::select! {
                    sending = to.send(bytes) => {
                        if sending.is_err() {
                            return;
                        }
                    }
                    _ = stopping.wait_for(|&stop| stop) => return,
                }
            }
            let mut lines = Vec::new();
            tokio::select! {
                biased;
                _ = stopping.wait_for(|&stop| stop) => return,
                () = to.closed() => return,
                Some(line) = following.lines.recv() => {
                    lines.push(line);
                    while lines.len() < WAITING {
                        let Ok(line) = following.lines.try_recv() else { break };
                        lines.push(line);
                    }
                }
                _ = beat.tick() => chunk.push('\n'),
            }
            if !given.iter().all(|about| may_read(about)) {
                return;
            }
            for line in lines {
                let (about, line) = &*line;
                let wanted = !sent.contains(&(line.run, line.number))
                    && asked.takes(about)
                    && asked.query.matches(line)
                    && (given.contains(about) || may_read(about));
                if wanted {
                    given.insert(about.clone());
                    chunk += &format!("{}\n", shape(about, line));
                }
            }
            let missed = following.missed();
            if missed > 0 {
                let text = format!("{missed} lines are missing here");
                let line = json!({"time": shown(now()), "level": "warn", "text": text});
                chunk += &format!("{line}\n");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(count: usize) -> Vec<(About, Line)> {
        (0..count).map(|_| Default::default()).collect()
    }

    #[test]
    fn a_slow_follower_is_told_how_many_it_missed() {
        let followers = Followers::default();
        let shop = Owner::tenant("shop").unwrap();
        let slow = followers.follow(&shop).unwrap();
        followers.hand_on(&shop, lines(WAITING + 3));
        followers.hand_on(&Owner::Installation, lines(1));
        assert_eq!(slow.lines.len(), WAITING);
        assert_eq!(slow.missed(), 3);
        assert_eq!(slow.missed(), 0);
    }

    #[test]
    fn there_is_room_for_a_hundred_in_all() {
        let followers = Followers::default();
        let held: Vec<_> = (0..ALL)
            .map(|n| {
                let owner = Owner::tenant(&format!("t{}", n / EACH)).unwrap();
                followers.follow(&owner).unwrap()
            })
            .collect();
        let more = Owner::tenant("more").unwrap();
        assert!(followers.follow(&more).is_none());
        drop(held);
        assert!(followers.follow(&more).is_some());
    }
}
