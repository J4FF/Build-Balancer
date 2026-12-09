// shot -- a picture of this machine's screen, for the main machine (proto::ORDER_SHOT)
//
// The order names an id.  The picture is taken on a thread of its own (a tool can take
// seconds) by bb_exec::screen, written into <data>/shots/, sent to the relay as a tree of one
// file -- sealed with the fleet's data key, as a job's outputs are -- and named in the status
// (WorkerStatus::shot), which goes out at once.  Then the file goes from here.  The worker's
// owner can switch it off (bb-worker config --screenshots no, the switch in the app); the
// main machine cannot switch it on again.  Every picture taken, and every one refused, is
// noted in the worker's log.

use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;

use bb_core::proto::{self, Shot};
use bb_core::util::now;
use plat::sync::Mutex;

use crate::engine::Worker;

/// one picture at a time: an order that comes meanwhile waits for it
static BUSY: Mutex<()> = Mutex::new(());

/// Take the picture the order `id` asks for, and tell the main machine in the status.
pub fn take(w: &Arc<Worker>, id: &str) {
    let _one = BUSY.lock();
    let mut shot = Shot { id: String::from(id), time: now(), ..Shot::default() };
    if w.cfg.lock().no_screenshots {
        plat::log_info("worker", "the main machine asked for a picture of the screen, and none was taken: they are switched off here");
        shot.error = String::from("pictures of the screen are switched off on this machine (there: bb-worker config --screenshots yes, or the switch in the app)");
    } else {
        let dir = plat::fs::join(&w.dir, "shots");
        plat::mkdir(&dir);
        let file = plat::fs::join(&dir, proto::SHOT_FILE);
        let sent = bb_exec::screen::capture(&file).and_then(|(width, height)| {
            let tree = bb_sync::scan_files(&dir, &[String::from(proto::SHOT_FILE)], &w.data)?;
            let picture = bb_sync::upload(&w.relay.fork(), &w.data, &dir, &tree, &mut |_, _| true)?.0;
            Ok((width, height, picture))
        });
        plat::delete(&file);
        match sent {
            Ok((width, height, picture)) => {
                plat::log_info("worker", &format!("a picture of the screen ({}x{}) was taken for the main machine", width, height));
                (shot.width, shot.height, shot.picture) = (width, height, picture);
            }
            Err(e) => {
                plat::log_warn("worker", &format!("the main machine asked for a picture of the screen, and there is none: {}", e));
                shot.error = e;
            }
        }
    }
    shot.time = now();
    *w.shot.lock() = shot;
    w.sched.lock().dirty = true;
    w.wake.notify_all();
}
