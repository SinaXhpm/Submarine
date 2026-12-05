//! Flow control for the picture of a VNC or RDP tab.
//!
//! The picture goes to the page as frames, a rectangle of RGBA each. The queue
//! between this process and the page has no limit, and nothing here asked
//! whether the page had drawn what it was sent. A page that is slow (a phone,
//! a busy desktop), hidden or stopped let the frames pile up in memory until
//! the process was killed, SSH sessions and all. A hostile server needs only a
//! few hundred bytes a second for it: a tiny update becomes a frame.
//!
//! So the page says how many bytes of frames it has drawn (`screen_ack`), and
//! a session holds its next frame back while more than `HIGH` bytes are
//! unanswered. What changes meanwhile is kept in the session's own picture
//! and a list of the changed places that never grows past one rectangle, so
//! memory stays at the picture plus `HIGH`, and the page gets one frame of what
//! it missed when it catches up. Nothing is dropped; a page that is gone for
//! a while sees the picture as it is now.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Bytes of frames sent and not yet drawn above which the next ones wait. One
/// frame is at most the whole picture (33 MB at the largest size), and the
/// check is made before a batch goes out, so a few of these are in flight at most.
pub const HIGH: u64 = 16 * 1024 * 1024;

/// The least one frame counts for, here and in the page (`MIN_FRAME` in
/// RemoteScreen.tsx). A tiny frame costs the page about what a big one does:
/// each under 1 KB is a script of its own for the webview to run. Counted by
/// their bytes, millions of them would pass under `HIGH`; so `HIGH` is 4096
/// frames at most, and a page that keeps up never comes near it.
pub const MIN_FRAME: usize = 4096;

/// What a frame of `bytes` counts for.
pub fn frame_cost(bytes: usize) -> usize {
    bytes.max(MIN_FRAME)
}

/// The desktop's size on its way to the page. A server can say a new size with
/// every rectangle it sends (12 bytes each), and each one makes the page reset
/// its canvas. So only the newest waits here, and it goes once a tick while
/// the page has room, and not at all when the page already has it.
#[derive(Default)]
pub struct PageSize {
    newest: Option<(u16, u16)>,
    page: Option<(u16, u16)>,
}

impl PageSize {
    /// The page was told `size` already.
    pub fn told(size: (u16, u16)) -> Self {
        Self { newest: None, page: Some(size) }
    }

    pub fn set(&mut self, size: (u16, u16)) {
        self.newest = Some(size);
    }

    /// A new page (the tab moved to another window), which has no size yet:
    /// `size` goes, whatever the one before had.
    pub fn anew(&mut self, size: (u16, u16)) {
        self.page = None;
        self.newest = Some(size);
    }

    /// A size is waiting to be looked at.
    pub fn waiting(&self) -> bool {
        self.newest.is_some()
    }

    /// The size to send now, if any. Called once a tick, with room.
    pub fn next(&mut self) -> Option<(u16, u16)> {
        let size = self.newest.take()?;
        if self.page == Some(size) {
            return None;
        }
        self.page = Some(size);
        Some(size)
    }
}

/// What one session has sent and the page has answered.
#[derive(Default)]
pub struct Flow {
    unanswered: AtomicU64,
    wake: tokio::sync::Notify,
}

impl Flow {
    /// A frame of `bytes` is on its way to the page. Counted before it goes: the answer can come back at once.
    pub fn sent(&self, bytes: usize) {
        self.unanswered.fetch_add(bytes as u64, Ordering::SeqCst);
    }

    /// The page drew `bytes` of what it was sent (or the frame never left). More than is
    /// outstanding counts as all of it: an answer twice, or one from before a reconnect.
    pub fn drawn(&self, bytes: u64) {
        let _ = self.unanswered.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| Some(n.saturating_sub(bytes)));
        self.wake.notify_waiters();
    }

    /// Whether the next frames may go.
    pub fn has_room(&self) -> bool {
        self.unanswered.load(Ordering::SeqCst) <= HIGH
    }

    /// Returns once there is room.
    pub async fn room(&self) {
        loop {
            // Made before the look: an answer between the two still wakes it.
            let woken = self.wake.notified();
            if self.has_room() {
                return;
            }
            woken.await;
        }
    }

    /// A new page: what the one before didn't answer never will be.
    fn reset(&self) {
        self.unanswered.store(0, Ordering::SeqCst);
        self.wake.notify_waiters();
    }
}

/// How frames reach a page: false once the page is gone.
pub type PageSend = Box<dyn Fn(Vec<u8>) -> bool + Send + Sync>;

/// The first byte of a frame that gives the desktop's size; the canvas the
/// picture is drawn on is made that size.
pub const SIZE_FRAME: u8 = 1;

/// Where a session's frames go: its tab's page. A tab can move to another
/// window (detach.rs). Meanwhile its frames are dropped (`park`), so the window
/// it left can close without that ending the session; and the page it moves
/// to gets nothing before a size, as its canvas has none yet.
pub struct FramePage(Mutex<PageTo>);

struct PageTo {
    send: PageSend,
    parked: bool,
    /// Just attached: only a size may go first.
    fresh: bool,
}

/// What became of a frame.
#[derive(Debug, PartialEq, Eq)]
pub enum Sent {
    Yes,
    /// Not sent: the tab is moving, or its new page has no size yet.
    Dropped,
    /// The page is gone.
    Gone,
}

impl FramePage {
    pub fn new(send: PageSend) -> Self {
        Self(Mutex::new(PageTo { send, parked: false, fresh: false }))
    }

    fn to(&self) -> std::sync::MutexGuard<'_, PageTo> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn send(&self, frame: Vec<u8>) -> Sent {
        let mut to = self.to();
        if to.parked || (to.fresh && frame.first() != Some(&SIZE_FRAME)) {
            return Sent::Dropped;
        }
        to.fresh = false;
        if (to.send)(frame) {
            Sent::Yes
        } else {
            Sent::Gone
        }
    }
}

/// One screen tab's attempt: its count and its page.
struct Screen {
    generation: u64,
    flow: Arc<Flow>,
    page: Arc<FramePage>,
}

/// The open screen tabs' flows, each with the attempt it belongs to: a
/// Reconnect starts a new one, and the old attempt's end must not take it away.
#[derive(Default, Clone)]
pub struct ScreenFlows(Arc<Mutex<HashMap<String, Screen>>>);

impl ScreenFlows {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Screen>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A new count for this tab's attempt, whose frames go to `page`.
    pub fn start(&self, session_id: &str, generation: u64, page: Arc<FramePage>) -> Arc<Flow> {
        let flow = Arc::new(Flow::default());
        self.map().insert(session_id.to_string(), Screen { generation, flow: Arc::clone(&flow), page });
        flow
    }

    /// The attempt is over.
    pub fn end(&self, session_id: &str, generation: u64) {
        let mut map = self.map();
        if map.get(session_id).is_some_and(|s| s.generation == generation) {
            map.remove(session_id);
        }
    }

    /// The page of this tab drew `bytes`. A tab with no session is ignored.
    pub fn drawn(&self, session_id: &str, bytes: u64) {
        let flow = self.map().get(session_id).map(|s| Arc::clone(&s.flow));
        if let Some(flow) = flow {
            flow.drawn(bytes);
        }
    }

    /// The tab is moving to another window: its frames are dropped until
    /// it's there (`reattach`). False when it has no session.
    pub fn park(&self, session_id: &str) -> bool {
        let page = self.map().get(session_id).map(|s| Arc::clone(&s.page));
        page.inspect(|page| page.to().parked = true).is_some()
    }

    /// The tab's page is `send` now (another window's, or its own again
    /// after a move that broke off): the count starts over, and nothing but a
    /// size goes first. The session must send the whole picture after this
    /// (`Cmd::Redraw`). False when the tab has no session.
    pub fn reattach(&self, session_id: &str, send: PageSend) -> bool {
        let Some((flow, page)) = self.map().get(session_id).map(|s| (Arc::clone(&s.flow), Arc::clone(&s.page))) else {
            return false;
        };
        {
            let mut to = page.to();
            to.send = send;
            to.parked = false;
            to.fresh = true;
        }
        flow.reset();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_wait_above_the_limit_and_go_on_with_the_answers() {
        let f = Flow::default();
        assert!(f.has_room());
        f.sent(HIGH as usize);
        assert!(f.has_room(), "exactly at the limit is still room");
        f.sent(1);
        assert!(!f.has_room());
        f.drawn(2);
        assert!(f.has_room());
        f.sent(10 * HIGH as usize);
        assert!(!f.has_room(), "one huge frame is held against the next, never refused");
        f.drawn(10 * HIGH);
        assert!(f.has_room());
    }

    #[test]
    fn tiny_frames_reach_the_limit_too() {
        let f = Flow::default();
        // Size frames, 5 bytes each: counted by their bytes, millions of them would pass.
        for _ in 0..(HIGH as usize / MIN_FRAME) {
            f.sent(frame_cost(5));
        }
        assert!(f.has_room());
        f.sent(frame_cost(5));
        assert!(!f.has_room(), "held after 4096 frames");
        assert_eq!(frame_cost(100_000), 100_000, "a big frame counts for what it is");
        // The page answers with the same count, or the unanswered would never go back down.
        let page = include_str!("../../src/components/RemoteScreen.tsx");
        assert!(page.contains(&format!("const MIN_FRAME = {MIN_FRAME};")), "RemoteScreen.tsx: MIN_FRAME must be {MIN_FRAME}");
        assert!(page.contains("ack(Math.max(MIN_FRAME,"), "RemoteScreen.tsx: a frame's answer counts it as here");
    }

    #[test]
    fn only_the_newest_size_goes_and_none_the_page_has() {
        let mut s = PageSize::default();
        assert_eq!(s.next(), None, "nothing said yet");
        s.set((800, 600));
        assert_eq!(s.next(), Some((800, 600)));
        // A flood of sizes in one tick: one frame, the newest.
        for i in 0..1000 {
            s.set((1000 + i, 700));
        }
        assert_eq!(s.next(), Some((1999, 700)));
        assert_eq!(s.next(), None, "one a tick");
        // Two sizes in turn, ending where it started: the page has it, nothing goes.
        s.set((1024, 768));
        s.set((1999, 700));
        assert!(s.waiting());
        assert_eq!(s.next(), None);
        assert!(!s.waiting());
        // Told before the session's loop started: the same.
        let mut s = PageSize::told((640, 480));
        s.set((640, 480));
        assert_eq!(s.next(), None);
        s.set((640, 500));
        assert_eq!(s.next(), Some((640, 500)));
        // A new page (the tab moved): the same size goes again.
        s.anew((640, 500));
        assert_eq!(s.next(), Some((640, 500)));
        assert_eq!(s.next(), None);
    }

    #[test]
    fn an_answer_for_more_than_was_sent_counts_as_all_of_it() {
        let f = Flow::default();
        f.drawn(u64::MAX);
        f.sent(HIGH as usize + 5);
        assert!(!f.has_room(), "an early answer didn't leave credit behind");
        f.drawn(u64::MAX);
        assert!(f.has_room());
        f.sent(100);
        f.drawn(100);
        f.drawn(100);
        f.sent(HIGH as usize + 1);
        assert!(!f.has_room(), "answered twice, still counted from zero");
    }

    fn page() -> Arc<FramePage> {
        Arc::new(FramePage::new(Box::new(|_| true)))
    }

    /// A test page: how it's sent to, what it got, and its `gone` switch.
    type Kept = (PageSend, Arc<Mutex<Vec<Vec<u8>>>>, Arc<std::sync::atomic::AtomicBool>);

    /// A page that keeps what it gets, and is gone once `gone` is set.
    fn kept() -> Kept {
        let got = Arc::new(Mutex::new(Vec::new()));
        let gone = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let send: PageSend = Box::new({
            let (got, gone) = (Arc::clone(&got), Arc::clone(&gone));
            move |f| {
                if gone.load(Ordering::SeqCst) {
                    return false;
                }
                got.lock().unwrap().push(f);
                true
            }
        });
        (send, got, gone)
    }

    #[test]
    fn a_tab_that_moves_drops_its_frames_and_its_new_page_starts_with_a_size() {
        let flows = ScreenFlows::default();
        let (send, old_got, old_gone) = kept();
        let page = Arc::new(FramePage::new(send));
        let flow = flows.start("tab", 1, Arc::clone(&page));
        assert_eq!(page.send(vec![2, 9]), Sent::Yes, "an open session's page takes any frame");
        flow.sent(HIGH as usize + 1);
        assert!(flows.park("tab"));
        // The window it left is closed meanwhile: that doesn't end the session.
        old_gone.store(true, Ordering::SeqCst);
        assert_eq!(page.send(vec![SIZE_FRAME, 1, 0, 1, 0]), Sent::Dropped);
        assert_eq!(page.send(vec![2, 1]), Sent::Dropped);
        assert_eq!(old_got.lock().unwrap().len(), 1);

        let (send, got, gone) = kept();
        assert!(flows.reattach("tab", send));
        assert!(flow.has_room(), "what the page it left didn't answer is forgotten");
        assert_eq!(page.send(vec![2, 2]), Sent::Dropped, "no picture before the size");
        assert_eq!(page.send(vec![SIZE_FRAME, 1, 0, 1, 0]), Sent::Yes);
        assert_eq!(page.send(vec![2, 3]), Sent::Yes);
        assert_eq!(*got.lock().unwrap(), [vec![SIZE_FRAME, 1, 0, 1, 0], vec![2, 3]]);
        gone.store(true, Ordering::SeqCst);
        assert_eq!(page.send(vec![2, 4]), Sent::Gone, "a page that is gone, not moving, still ends it");

        assert!(!flows.park("no such tab"));
        assert!(!flows.reattach("no such tab", Box::new(|_| true)));
    }

    #[test]
    fn a_reconnect_has_its_own_count_and_the_old_end_leaves_it_alone() {
        let flows = ScreenFlows::default();
        let old = flows.start("tab", 1, page());
        old.sent(HIGH as usize + 1);
        let new = flows.start("tab", 2, page());
        assert!(new.has_room());
        flows.drawn("tab", u64::MAX);
        assert!(!old.has_room(), "answers go to the tab's current attempt");
        flows.end("tab", 1);
        new.sent(HIGH as usize + 10);
        flows.drawn("tab", 1);
        assert!(!new.has_room(), "the old attempt ending didn't remove the new one's count");
        flows.drawn("tab", u64::MAX);
        assert!(new.has_room());
        flows.end("tab", 2);
        flows.drawn("tab", 5);
        flows.drawn("no such tab", 5);
    }

    #[tokio::test]
    async fn room_returns_when_the_page_answers_and_not_before() {
        let f = Arc::new(Flow::default());
        f.sent(HIGH as usize * 2);
        let waiter = tokio::spawn({
            let f = Arc::clone(&f);
            async move { f.room().await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!waiter.is_finished(), "no room yet");
        f.drawn(HIGH);
        tokio::time::timeout(std::time::Duration::from_secs(5), waiter).await.expect("woken by the answer").unwrap();
        // Already room: returns at once.
        tokio::time::timeout(std::time::Duration::from_secs(5), f.room()).await.expect("room");
    }
}
