//! Moving the tonearm the way an automatic deck does: up, across, down, and
//! then along the groove for as long as the music lasts.

use crate::scene::deck::{ArmPose, RAISED};

/// How fast the arm may swing, radians a second, and how fast it may take
/// to get there. It should look driven, not thrown.
const SWING: f32 = 0.34;
const SWING_GAIN: f32 = 0.75;
/// The same for raising and lowering it. Lowering is damped, so that the
/// stylus settles into the groove instead of dropping.
const RAISE: f32 = 0.115;
const LOWER: f32 = 0.060;
const LIFT_GAIN: f32 = 0.32;
/// Within this of where it is wanted, the arm is close enough to come down
/// and, once down, to be drawn along by the groove. Further off, it has to
/// be lifted over: a different track, or a jump within this one.
const CLOSE: f32 = 0.010;

/// The arm's drive.
#[derive(Clone, Copy, Debug)]
pub struct Cue {
    pose: ArmPose,
    swing: f32,
    lift: f32,
}

/// Bring `speed` toward what would take `off` to nothing: as fast as is
/// allowed, but never faster than could still be stopped in time.
fn drive(speed: &mut f32, off: f32, most: f32, gain: f32, dt: f32) -> f32 {
    let wanted = off.signum() * most.min((2.0 * gain * off.abs() * 0.8).sqrt());
    let change = (wanted - *speed).clamp(-gain * dt, gain * dt);
    *speed += change;
    let step = *speed * dt;
    // The last hair's breadth is covered at once, and at rest.
    if step.abs() >= off.abs() || (off.abs() < 2e-5 && speed.abs() < 1e-3) {
        *speed = 0.0;
        return off;
    }
    step
}

impl Cue {
    pub fn new() -> Cue {
        Cue { pose: ArmPose::parked(), swing: 0.0, lift: 0.0 }
    }

    pub fn pose(&self) -> ArmPose {
        self.pose
    }

    /// Where the arm belongs: in the groove, that far through a side, or in
    /// its cradle.
    fn target(groove: Option<f32>) -> ArmPose {
        groove.map_or_else(ArmPose::parked, ArmPose::playing)
    }

    /// Be there already. For when nobody was looking.
    pub fn jump(&mut self, groove: Option<f32>) {
        *self = Cue { pose: Cue::target(groove), swing: 0.0, lift: 0.0 };
    }

    /// Let `dt` seconds go by. Returns whether the arm is on its way
    /// somewhere, and so has to be drawn every frame; following the groove
    /// is far too slow to count.
    pub fn step(&mut self, groove: Option<f32>, dt: f32) -> bool {
        let to = Cue::target(groove);
        let off = to.yaw - self.pose.yaw;
        let down = (self.pose.lift - to.lift).abs() < 1e-4;
        let settled = down && self.swing == 0.0;
        if settled && (off == 0.0 || (groove.is_some() && off.abs() < CLOSE)) {
            self.pose = ArmPose { yaw: self.pose.yaw + off * (1.0 - (-dt / 0.6).exp()), lift: to.lift };
            self.lift = 0.0;
            return false;
        }
        // Clear of the cradle or the record before anything else, and over
        // its mark before it is let down.
        let height = if off.abs() > CLOSE * 0.2 { RAISED } else { to.lift };
        let up = height - self.pose.lift;
        self.pose.lift += drive(&mut self.lift, up, if up > 0.0 { RAISE } else { LOWER }, LIFT_GAIN, dt);
        if self.pose.lift > RAISED * 0.8 || off.abs() <= CLOSE * 0.2 {
            self.pose.yaw += drive(&mut self.swing, off, SWING, SWING_GAIN, dt);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::deck::LIFT;

    const DT: f32 = 1.0 / 60.0;

    /// Run until the arm is where it belongs, checking every frame on the way.
    fn run(cue: &mut Cue, groove: Option<f32>, mut each: impl FnMut(ArmPose, ArmPose)) -> f32 {
        for i in 0..1200 {
            let before = cue.pose();
            let moving = cue.step(groove, DT);
            each(before, cue.pose());
            if !moving {
                return i as f32 * DT;
            }
        }
        panic!("the arm never got there: {cue:?}");
    }

    #[test]
    fn it_lifts_before_it_swings_and_lands_softly() {
        let mut cue = Cue::new();
        let mut last = 0.0;
        let secs = run(&mut cue, Some(0.0), |a, b| {
            // The cradle holds the arm until it is clear of it.
            if (b.yaw - a.yaw).abs() > 1e-6 && (b.yaw - ArmPose::playing(0.0).yaw).abs() > CLOSE {
                assert!(b.lift > LIFT + 0.004, "swung at a lift of {}", b.lift);
            }
            last = (b.lift - a.lift) / DT;
        });
        assert!((1.5..5.0).contains(&secs), "took {secs} s");
        assert!(last.abs() < 0.02, "came down at {last} radians a second");
        assert_eq!(cue.pose(), ArmPose::playing(0.0));
    }

    #[test]
    fn it_never_jerks() {
        let mut cue = Cue::new();
        let mut speed = 0.0f32;
        // Sent out, called back half way, and sent out again.
        for groove in [Some(0.4), None, Some(0.9)] {
            for _ in 0..70 {
                let a = cue.pose().yaw;
                cue.step(groove, DT);
                let now = (cue.pose().yaw - a) / DT;
                assert!((now - speed).abs() <= SWING_GAIN * DT * 1.5 + 0.02, "from {speed} to {now} in a frame");
                speed = now;
            }
        }
    }

    #[test]
    fn it_follows_the_groove_without_lifting() {
        let mut cue = Cue::new();
        cue.jump(Some(0.30));
        for i in 0..600 {
            let moving = cue.step(Some(0.30 + i as f32 * 1e-4), DT);
            assert!(!moving && cue.pose().lift == 0.0);
        }
        assert!((cue.pose().yaw - ArmPose::playing(0.36).yaw).abs() < 0.003);
    }

    #[test]
    fn it_goes_home() {
        let mut cue = Cue::new();
        cue.jump(Some(0.8));
        run(&mut cue, None, |_, _| {});
        assert_eq!(cue.pose(), ArmPose::parked());
    }
}
