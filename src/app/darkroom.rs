//! The darkroom: where rooms are baked, on a thread of its own.
//!
//! The app says which rooms it would like, in order of need, and that is all
//! it ever says. The darkroom works its way down the list a tile at a time
//! and hands over whatever becomes fit to be shown. When the list changes it
//! carries on with the new one; what was half done is set aside for a while,
//! in case it is asked for again. Nothing here waits for the screen, and
//! nothing on the screen waits for this.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::render::arm::{self, Key};
use crate::render::bake::{self, KeyJob, Pace, Quality, Room, RoomJob, Stage};
use crate::render::cache;
use crate::render::gpu::{Gpu, Tex};
use crate::render::trace::megabytes_held;
use crate::scene::deck::ArmPose;
use crate::scene::pressing::Pressing;
use crate::scene::Preset;
use crate::support::textfit::Survey;

/// A whole room: 128 paths a pixel, which the cleaning makes look like many
/// more. `scripts/noise.py` is how that was measured.
const ROOM: Quality = Quality { passes: 32, spp: 4 };
/// The arm in each of its places. Its shade is a share of the room's light
/// and not light itself, and settles sooner.
const ARM: Quality = Quality { passes: 16, spp: 4 };
/// The arm where it happens to be when a room is first shown.
const ROUGH: Quality = Quality { passes: 4, spp: 4 };
/// A bake is speckled until it has had this many passes, and a speckled
/// room is worse than a short wait: the old picture stays up until then.
const PRESENTABLE: u32 = 8;
/// Unless there is no old picture, when anything beats black.
const AT_ONCE: u32 = 2;
/// Once a room is on screen it is cleaned and shown again every so many
/// passes, not every one: cleaning costs about as much as a pass does.
const REFRESH: u32 = 4;
/// How long a half-baked room is kept when nobody wants it. It is a couple
/// of hundred megabytes, too much to hold for long against the chance.
const LEFTOVER: Duration = Duration::from_secs(120);

/// A room somebody would like, at one size.
#[derive(Clone, Debug)]
pub struct Want {
    /// What the finished room is kept under; two wants with the same key
    /// are the same picture.
    pub key: String,
    preset: Preset,
    press: Pressing,
    size: (u32, u32),
}

impl Want {
    pub fn new(preset: &Preset, press: &Pressing, size: (u32, u32)) -> Want {
        Want { key: cache::key(preset, press, size), preset: preset.clone(), press: press.clone(), size }
    }
}

/// Something to show, and the key of the room it belongs to.
pub struct Print {
    pub key: String,
    pub what: What,
    /// Whether that is the last there will be of this room.
    pub done: bool,
}

pub enum What {
    /// How far a room is from being fit to be seen, from 0 to 1.
    Soon(f32),
    /// A room with its arm, and where on it words could be read. It comes
    /// once when it can first be shown and once when it is finished.
    Room(Room, Arc<Survey>),
    /// The picture handed over before now has more light in it.
    Clearer,
    /// The arm, traced in more places.
    Arm(Vec<Arc<Key>>),
}

/// What the main thread has asked for.
#[derive(Clone)]
struct Orders {
    /// Rooms for the walls that are up, the main display's first.
    now: Arc<[Want]>,
    /// Rooms to have ready, for when there is nothing else to do.
    later: Arc<[Want]>,
    /// Goes up with every new list, so that a wall just put up is told what
    /// there is already.
    issue: u32,
    /// Goes up with anything that could change what there is to do.
    news: u32,
    /// Where the arm is.
    pose: ArmPose,
    /// Whether something on screen is moving, and has to go on doing so.
    moving: bool,
    /// Whether there is power to spare for work nobody is waiting on.
    spare: bool,
    /// Whether anybody can see the walls.
    watched: bool,
    stop: bool,
}

struct Desk {
    orders: Mutex<Orders>,
    bell: Condvar,
}

impl Desk {
    fn orders(&self) -> MutexGuard<'_, Orders> {
        self.orders.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Change the orders, and wake the darkroom if that is news to it.
    fn change(&self, change: impl FnOnce(&mut Orders) -> bool) {
        let mut orders = self.orders();
        if change(&mut orders) {
            orders.news += 1;
            self.bell.notify_one();
        }
    }
}

/// The main thread's end of it.
pub struct Darkroom {
    desk: Arc<Desk>,
    prints: Receiver<Print>,
}

impl Darkroom {
    /// `nudge` is called, on the darkroom's thread, whenever there is
    /// something to collect.
    pub fn open(gpu: Arc<Gpu>, nudge: fn()) -> Darkroom {
        let orders = Orders {
            now: Arc::new([]),
            later: Arc::new([]),
            issue: 0,
            news: 0,
            pose: ArmPose::parked(),
            moving: false,
            spare: false,
            watched: true,
            stop: false,
        };
        let desk = Arc::new(Desk { orders: Mutex::new(orders), bell: Condvar::new() });
        let (tx, prints) = channel();
        let theirs = desk.clone();
        std::thread::Builder::new()
            .name("darkroom".into())
            .spawn(move || work(&gpu, &theirs, &tx, nudge))
            .expect("a thread to bake on");
        Darkroom { desk, prints }
    }

    /// Replace the list: the rooms the walls need, and the ones to have
    /// ready for later.
    pub fn order(&self, now: Vec<Want>, later: Vec<Want>) {
        self.desk.change(|o| {
            (o.now, o.later) = (now.into(), later.into());
            o.issue += 1;
            true
        });
    }

    /// How things stand, for deciding what to do next and how hard to work.
    pub fn keep_posted(&self, pose: ArmPose, moving: bool, spare: bool, watched: bool) {
        self.desk.change(|o| {
            o.pose = pose;
            let news = (o.moving, o.spare, o.watched) != (moving, spare, watched);
            (o.moving, o.spare, o.watched) = (moving, spare, watched);
            news
        });
    }

    /// Everything handed over since the last time.
    pub fn collect(&self) -> Vec<Print> {
        self.prints.try_iter().collect()
    }
}

impl Drop for Darkroom {
    fn drop(&mut self) {
        self.desk.change(|o| {
            o.stop = true;
            true
        });
    }
}

/// One room, somewhere between being asked for and being done.
struct Work {
    want: Want,
    doing: Doing,
    /// The scene, for as long as there is anything left to trace in it.
    stage: Option<Stage>,
    /// What there is to show so far. Until it has an arm it is not shown.
    room: Option<Room>,
    /// The arm in the places it has been traced properly.
    arm: Vec<Arc<Key>>,
    /// What the shade of the arm falls on.
    land: Option<Tex>,
    asked: Instant,
    touched: Instant,
}

/// What came of a little more work.
enum News {
    Soon(f32),
    Room,
    Clearer,
    Arm,
}

enum Doing {
    Nothing,
    /// Tracing the room.
    Room(Box<RoomJob>),
    /// Tracing the arm where it is now, in a hurry, so that the room can be
    /// shown. The room may have to be finished after that.
    Rough(Box<KeyJob>, Option<Box<RoomJob>>),
    /// Tracing the arm in the rest of its places.
    Arm(Vec<ArmPose>, Option<Box<KeyJob>>),
    Done,
}

impl Work {
    fn new(want: Want) -> Work {
        let now = Instant::now();
        Work { want, doing: Doing::Nothing, stage: None, room: None, arm: vec![], land: None, asked: now, touched: now }
    }

    fn done(&self) -> bool {
        matches!(self.doing, Doing::Done)
    }

    /// Whether there is anything a wall could show.
    fn presentable(&self) -> bool {
        self.room.as_ref().is_some_and(|r| !r.keys.is_empty())
    }

    /// `SPINDLE_STATS=1` prints how long each stage of a room took.
    fn note(&self, what: &str) {
        if std::env::var_os("SPINDLE_STATS").is_some() {
            let (w, h) = self.want.size;
            let (secs, held) = (self.asked.elapsed().as_secs_f32(), megabytes_held());
            eprintln!("{} {what} after {secs:.1}s ({w}x{h}), {held} MB on the GPU", self.want.preset.id);
        }
    }

    /// What to tell the walls that are to show this.
    fn tell(&self, gpu: &Gpu, pose: ArmPose, news: News) -> Option<What> {
        let room = self.room.as_ref().filter(|_| self.presentable());
        Some(match news {
            News::Soon(share) => What::Soon(share),
            News::Clearer => What::Clearer,
            News::Room => What::Room(room?.clone(), Arc::new(bake::look_over(gpu, room?, pose))),
            News::Arm => What::Arm(room?.keys.clone()),
        })
    }

    /// Do a little more: a tile, usually.
    fn step(&mut self, gpu: &Gpu, pace: Pace, pose: ArmPose, enough: u32) -> Option<News> {
        self.touched = Instant::now();
        let key = self.want.key.clone();
        if let Doing::Nothing = self.doing {
            self.room = cache::find(gpu, &key);
            if self.presentable() {
                self.note("found");
                self.doing = Doing::Done;
                return Some(News::Room);
            }
        }
        let stage = self.stage.get_or_insert_with(|| Stage::new(gpu, &self.want.preset, &self.want.press, self.want.size));
        let rough = |room: &Room| Box::new(KeyJob::new(gpu, stage, &room.rig, pose, ROUGH));
        match std::mem::replace(&mut self.doing, Doing::Done) {
            Doing::Nothing => {
                self.doing = match &self.room {
                    // Found, but without its arm.
                    Some(room) => Doing::Rough(rough(room), None),
                    None => Doing::Room(Box::new(RoomJob::new(gpu, stage, ROOM))),
                };
                None
            }
            Doing::Room(mut job) => {
                let pass = job.step(gpu, stage, pace);
                let Some(room) = self.room.as_mut() else {
                    if pass && job.passes_done() >= enough {
                        let layers = gpu.layers(stage.w, stage.h);
                        job.resolve(gpu, stage, &layers);
                        let look = stage.built.look;
                        let bloom = Arc::new(gpu.bloom(&layers, look.exposure));
                        let rig = Arc::new(arm::Rig::new(gpu, stage, pace));
                        let room = self.room.insert(Room { layers: Arc::new(layers), bloom, look, rig, keys: vec![] });
                        self.doing = Doing::Rough(rough(room), Some(job));
                        return None;
                    }
                    let soon = job.progress() * ROOM.passes as f32 / enough as f32;
                    self.doing = Doing::Room(job);
                    return Some(News::Soon(soon.min(1.0)));
                };
                if job.done() {
                    job.resolve(gpu, stage, &room.layers);
                    drop(job);
                    room.bloom = Arc::new(gpu.bloom(&room.layers, room.look.exposure));
                    room.layers = Arc::new(cache::keep(gpu, &key, room));
                    self.doing = Doing::Arm(arm::places(), None);
                    self.note("finished");
                    return Some(News::Room);
                }
                let clearer = pass && job.passes_done() % REFRESH == 0;
                if clearer {
                    job.resolve(gpu, stage, &room.layers);
                }
                self.doing = Doing::Room(job);
                clearer.then_some(News::Clearer)
            }
            Doing::Rough(mut job, rest) => {
                job.step(gpu, stage, pace);
                if !job.done() {
                    self.doing = Doing::Rough(job, rest);
                    return None;
                }
                let room = self.room.as_mut()?;
                let land = self.land.get_or_insert_with(|| bake::survey_shade(gpu, stage, &room.rig, pace));
                room.keys = vec![Arc::new(job.resolved(gpu, &room.rig, land))];
                self.doing = match rest {
                    Some(job) => Doing::Room(job),
                    None => Doing::Arm(arm::places(), None),
                };
                self.note("fit to be seen");
                Some(News::Room)
            }
            Doing::Arm(mut left, job) => {
                let room = self.room.as_mut()?;
                if let Some(mut job) = job {
                    job.step(gpu, stage, pace);
                    if !job.done() {
                        self.doing = Doing::Arm(left, Some(job));
                        return None;
                    }
                    let land = self.land.get_or_insert_with(|| bake::survey_shade(gpu, stage, &room.rig, pace));
                    self.arm.push(Arc::new(job.resolved(gpu, &room.rig, land)));
                    if !left.is_empty() {
                        // The rough one stays till all the rest are there,
                        // so that the arm changes its looks only once.
                        room.keys.truncate(1);
                        room.keys.extend(self.arm.iter().cloned());
                        self.doing = Doing::Arm(left, None);
                        return Some(News::Arm);
                    }
                }
                // Nearest first: that is where it will be wanted soonest.
                let off = |p: &ArmPose| (p.yaw - pose.yaw).abs();
                if let Some(next) = (0..left.len()).min_by(|&a, &b| off(&left[a]).total_cmp(&off(&left[b]))) {
                    let place = left.swap_remove(next);
                    self.doing = Doing::Arm(left, Some(Box::new(KeyJob::new(gpu, stage, &room.rig, place, ARM))));
                    return None;
                }
                room.keys = cache::keep_arm(gpu, &key, &std::mem::take(&mut self.arm));
                (self.stage, self.land) = (None, None);
                self.note("done");
                Some(News::Arm)
            }
            Doing::Done => None,
        }
    }

    /// Done, and nobody is looking at it: what is on disk is enough.
    fn put_away(&mut self) {
        if self.done() {
            self.room = None;
        }
    }
}

/// The next room to do something about, and whether somebody is waiting.
fn next<'a>(orders: &'a Orders, bench: &[Work]) -> Option<(&'a Want, bool)> {
    let on_bench = |want: &Want| bench.iter().find(|w| w.want.key == want.key);
    if orders.watched || orders.spare {
        // Something for every wall comes before perfection on any.
        let blank = |want: &&Want| on_bench(want).is_none_or(|w| !w.presentable());
        let rough = |want: &&Want| on_bench(want).is_none_or(|w| !w.done());
        if let Some(want) = orders.now.iter().find(blank).or_else(|| orders.now.iter().find(rough)) {
            return Some((want, orders.watched));
        }
    }
    let undone = |want: &&Want| on_bench(want).map_or_else(|| !cache::has(&want.key), |w| !w.done());
    orders.later.iter().filter(|_| orders.spare).find(undone).map(|want| (want, false))
}

fn work(gpu: &Gpu, desk: &Desk, prints: &Sender<Print>, nudge: fn()) {
    let mut bench: Vec<Work> = vec![];
    let mut issue = 0;
    let mut shown_any = false;
    loop {
        let orders = desk.orders().clone();
        if orders.stop {
            return;
        }
        let send = |work: &Work, news: News| {
            if let Some(what) = work.tell(gpu, orders.pose, news) {
                let _ = prints.send(Print { key: work.want.key.clone(), what, done: work.done() });
                nudge();
            }
        };
        let on = |list: &[Want], w: &Work| list.iter().any(|want| want.key == w.want.key);
        bench.retain(|w| on(&orders.now, w) || (orders.spare && on(&orders.later, w)) || (!w.done() && w.touched.elapsed() < LEFTOVER));
        for work in &mut bench {
            if !on(&orders.now, work) {
                work.put_away();
            } else if work.done() && !work.presentable() {
                // Wanted again after being put away.
                work.doing = Doing::Nothing;
            } else if orders.issue != issue {
                // There may be a new wall that has none of this yet.
                send(work, News::Room);
            }
        }
        issue = orders.issue;

        let Some((want, waited_for)) = next(&orders, &bench) else {
            let desk_now = desk.orders();
            if desk_now.news == orders.news {
                // Woken by any news, and otherwise only to clear out leftovers.
                let nap = if bench.iter().all(Work::done) { Duration::from_secs(3600) } else { LEFTOVER };
                drop(desk.bell.wait_timeout(desk_now, nap));
            }
            continue;
        };
        let at = bench.iter().position(|w| w.want.key == want.key).unwrap_or_else(|| {
            let mut work = Work::new(want.clone());
            // The same room for another display need not be built again.
            let same = |w: &&Work| w.want.preset == want.preset && w.want.press == want.press;
            work.stage = bench.iter().filter(same).find_map(|w| w.stage.as_ref()).map(|s| s.resized(want.size.0, want.size.1));
            bench.push(work);
            bench.len() - 1
        });
        // Flat out while somebody is waiting, in tiles short enough that
        // whatever is moving on screen still gets its turn. For a room that
        // is not needed yet, leave the GPU alone most of the time.
        let pace = match (waited_for, orders.moving) {
            (true, false) => Pace::FLAT_OUT,
            (true, true) => Pace { tile_secs: 0.005, nonstop: true },
            (false, _) => Pace { tile_secs: 0.005, nonstop: false },
        };
        let began = Instant::now();
        let enough = if shown_any { PRESENTABLE } else { AT_ONCE };
        let work = &mut bench[at];
        objc2::rc::autoreleasepool(|_| {
            if let Some(news) = work.step(gpu, pace, orders.pose, enough).filter(|_| on(&orders.now, work)) {
                shown_any |= matches!(news, News::Room);
                send(work, news);
            }
        });
        if work.done() {
            gpu.tidy();
        }
        if !waited_for {
            let rest = if orders.moving { 3 } else { 1 };
            std::thread::sleep((began.elapsed() * rest).min(Duration::from_millis(60)));
        }
    }
}
