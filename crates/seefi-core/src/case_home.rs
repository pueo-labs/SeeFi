//! Case 002: "Who ran to the front window at 2:14 PM?"
//!
//! Runs a deterministic synthetic household scenario through SeeFi's real Wilson–Patwari
//! Radio Tomographic Imaging (RTI) forward model and solver (`RtiSolver`). Following
//! `docs/voice.md`, every joke stays physically honest: radio sees moving attenuation shadows,
//! blind spots outside the sensor ring, and offline nodes — never faces, dogs, or empty rooms.

use crate::error::CoreError;
use crate::home_map::{ActivityTimeline, HomeFloorplan, HomePreset, extract_activity_timeline};
use crate::provenance::SourceKind;
use crate::rti::{RtiReconstruction, RtiSolver, SyntheticScatterer};

const STEP_MS: u64 = 1_000;
const END_MS: u64 = 48_000;

/// Something tappable on the home floorplan during Case 002.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeSuspect {
    /// The lighter, fast shadow that dashed to the Front Window at 9 s.
    FastRunner,
    /// The heavier, slower shadow that walked from the Kitchen at 27 s.
    SlowWalker,
    /// The hatched Porch outside the sensor ring (blind spot).
    PorchBlindSpot,
    /// Perimeter node N8 along the front wall when it drops offline at 35–40 s.
    DroppedNode,
    /// The quiet Living Room area during 0–8 s (stillness never proves emptiness).
    QuietCouch,
    /// Empty floor / missed target.
    Floor,
}

/// What moves Case 002 to its next scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeNeed {
    /// Tapping this target on the floorplan.
    Tap(HomeSuspect),
    /// Pressing the button with this index.
    Button(usize),
}

/// One scene in Case 002.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeScene {
    /// Narrator text (paragraphs separated by `\n`).
    pub text: &'static str,
    /// Button labels, when a button advances the scene.
    pub buttons: &'static [&'static str],
    /// Required action.
    pub need: HomeNeed,
    /// Recording timestamp shown for this scene (milliseconds).
    pub at_ms: u64,
}

const fn talk(text: &'static str, buttons: &'static [&'static str], at_ms: u64) -> HomeScene {
    HomeScene {
        text,
        buttons,
        need: HomeNeed::Button(0),
        at_ms,
    }
}

const fn ask(text: &'static str, who: HomeSuspect, at_ms: u64) -> HomeScene {
    HomeScene {
        text,
        buttons: &[],
        need: HomeNeed::Tap(who),
        at_ms,
    }
}

/// Every scene follows from the last by "but" or "therefore".
const HOME_SCENES: [HomeScene; 10] = [
    talk(
        "2:14 PM. Something knocked at the porch. Then the barking started.\n\
         Twelve ESP32 boards taped around the walls watched the radio dim. No cameras.",
        &["Open the replay"],
        4_000,
    ),
    ask(
        "At 0:04 the floor is calm. Nobody shows up in the Living Room.\n\
         Does that mean the house is empty? Tap the Living Room.",
        HomeSuspect::QuietCouch,
        4_000,
    ),
    talk(
        "Wrong assumption if you said empty. Radio misses people who sit still on a couch.\n\
         Therefore a calm map only means no change was strong enough to see.",
        &["Jump to 0:11"],
        11_000,
    ),
    ask(
        "But at 0:11 a lighter, fast shadow shoots from the Living Room through the Hallway \
         toward the Front Window. Tap that moving shadow.",
        HomeSuspect::FastRunner,
        11_000,
    ),
    talk(
        "About 1.5 m/s, lighter attenuation. At the Front Window it paces back and forth.\n\
         Could it be the dog barking at the mailman? Maybe. Radio only measures a shadow, \
         never paws or faces. But why didn't the mailman appear on the map?",
        &["Show the outside"],
        16_000,
    ),
    ask(
        "Tap the hatched area outside the top wall.",
        HomeSuspect::PorchBlindSpot,
        16_000,
    ),
    talk(
        "The Porch sits outside the sensor ring. No link crosses it.\n\
         Therefore SeeFi hatches it instead of pretending nothing walked past.",
        &["Jump to 0:31"],
        31_000,
    ),
    ask(
        "Then a second shadow leaves the Kitchen — heavier and slower. Tap it.",
        HomeSuspect::SlowWalker,
        31_000,
    ),
    ask(
        "Wait — at 0:37 the link count drops and node N8 turns red. Did a third person sneak in?\n\
         Tap the offline node along the top wall.",
        HomeSuspect::DroppedNode,
        37_000,
    ),
    talk(
        "Case closed. N8 lost power for five seconds; SeeFi widened its rings instead of \
         guessing. Both shadows drifted back to the Living Room by 0:46.\n\
         Staged with synthetic radio physics. Real hallways are noisier.",
        &["Play it again"],
        46_000,
    ),
];

/// Complete generated scenario ready for playback in the browser viewer, CLI, or desktop UI.
#[derive(Debug, Clone)]
pub struct FrontWindowScenario {
    /// Starter `RanchHome` floorplan.
    pub floorplan: HomeFloorplan,
    /// Precomputed timestamped RTI reconstructions (one per second, 0..=48 s).
    pub frames: Vec<RtiReconstruction>,
    /// Offline node IDs for each frame (`frames.len()`).
    pub offline_nodes: Vec<Vec<usize>>,
    /// Extracted zone activity timeline and fading trails.
    pub activity: ActivityTimeline,
    /// Total links in the full 12-node mesh (`66`).
    pub total_links: usize,
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t.clamp(0.0, 1.0)
}

/// Active synthetic scatterers and offline node IDs at timestamp `ms`.
fn scenario_state(ms: u64) -> (Vec<SyntheticScatterer>, Vec<usize>) {
    let s = ms as f32 / 1_000.0;
    let mut targets = Vec::new();
    let mut offline = Vec::new();

    // Fast, lighter shadow: Living Room -> Hallway -> Front Window pacing -> back
    if (9.0..=44.0).contains(&s) {
        let (x, y) = if s <= 13.0 {
            let t = (s - 9.0) / 4.0;
            if t < 0.5 {
                let u = t * 2.0;
                (lerp(-2.3, 0.2, u), lerp(-1.4, 0.5, u))
            } else {
                let u = (t - 0.5) * 2.0;
                (lerp(0.2, 0.4, u), lerp(0.5, 2.2, u))
            }
        } else if s <= 40.0 {
            let pace = ((s - 13.0) * 1.4).sin() * 0.45;
            (0.4 + pace, 2.15)
        } else {
            let t = (s - 40.0) / 4.0;
            (lerp(0.4, -2.0, t), lerp(2.15, -1.2, t))
        };
        targets.push(SyntheticScatterer {
            x_m: x,
            y_m: y,
            radius_m: 0.24,
            attenuation_db_per_m: 9.5,
            behind_wall: y > 0.2,
        });
    }

    // Heavier, slower shadow: Kitchen -> Hallway -> Front Window -> Living Room
    if (27.0..=45.0).contains(&s) {
        let (x, y) = if s <= 34.0 {
            let t = (s - 27.0) / 7.0;
            if t < 0.5 {
                let u = t * 2.0;
                (lerp(2.7, 0.6, u), lerp(-1.4, 0.4, u))
            } else {
                let u = (t - 0.5) * 2.0;
                (lerp(0.6, 0.9, u), lerp(0.4, 1.8, u))
            }
        } else if s <= 40.0 {
            (0.9, 1.8)
        } else {
            let t = (s - 40.0) / 5.0;
            (lerp(0.9, -1.5, t), lerp(1.8, -1.3, t))
        };
        targets.push(SyntheticScatterer {
            x_m: x,
            y_m: y,
            radius_m: 0.34,
            attenuation_db_per_m: 14.0,
            behind_wall: y > 0.2,
        });
    }

    // Node N8 drops offline for 35..=40 s (honest link outage, not a third person).
    if (35.0..=40.0).contains(&s) {
        offline.push(8);
    }

    (targets, offline)
}

/// Generate Case 002's full synthetic RTI reconstruction sequence using SeeFi's real solver.
pub fn generate_front_window_scenario() -> Result<FrontWindowScenario, CoreError> {
    let floorplan = HomePreset::RanchHome.floorplan();
    let solver = RtiSolver::build(
        floorplan.room,
        floorplan.nodes.clone(),
        36,
        30,
        0.14,
        0.85,
        0.22,
    )?;
    let total_links = solver.links.len();
    let mut frames = Vec::with_capacity(((END_MS / STEP_MS) + 1) as usize);
    let mut offline_nodes = Vec::with_capacity(frames.capacity());

    let mut ms = 0u64;
    while ms <= END_MS {
        let (targets, offline) = scenario_state(ms);
        let deltas = solver.simulate_link_deltas(&targets, 0.14, 0xCA5E_0002 + ms);
        let mut recon = if offline.is_empty() {
            solver.reconstruct(SourceKind::Synthetic, &deltas)?
        } else {
            let masked: Vec<Option<f32>> = solver
                .links
                .iter()
                .enumerate()
                .map(|(li, link)| {
                    let a = solver.nodes[link.a].id;
                    let b = solver.nodes[link.b].id;
                    (!offline.contains(&a) && !offline.contains(&b)).then_some(deltas[li])
                })
                .collect();
            solver.reconstruct_masked(SourceKind::Synthetic, &masked)?
        };
        recon.log_ts_ms = Some(ms);
        frames.push(recon);
        offline_nodes.push(offline);
        ms += STEP_MS;
    }

    let activity = extract_activity_timeline(&floorplan, &frames, total_links);
    Ok(FrontWindowScenario {
        floorplan,
        frames,
        offline_nodes,
        activity,
        total_links,
    })
}

/// Export Case 002 as a replayable RTI mesh CSV (`ts_ms,tx_id,rx_id,rssi_dbm`).
pub fn generate_front_window_mesh_csv() -> Result<String, CoreError> {
    let floorplan = HomePreset::RanchHome.floorplan();
    let solver = RtiSolver::build(
        floorplan.room,
        floorplan.nodes.clone(),
        36,
        30,
        0.14,
        0.85,
        0.22,
    )?;
    let base_rssi: Vec<f32> = solver
        .links
        .iter()
        .map(|l| {
            let fs = -44.0 - 20.0 * l.length_m.max(0.5).log10();
            if l.crosses_wall {
                fs - solver.room.partition_loss_db
            } else {
                fs
            }
        })
        .collect();

    let mut out = String::from(
        "# SeeFi Case 002 synthetic 12-node RTI mesh (\"Who ran to the front window?\")\nts_ms,tx_id,rx_id,rssi_dbm\n",
    );
    // 5 quiet baseline epochs so `RtiMeshTracker` calibrates cleanly before 0:09.
    for epoch in 0..5u64 {
        let ts = epoch * 400;
        let noise = solver.simulate_link_deltas(&[], 0.14, 0xB000 + epoch);
        for (li, link) in solver.links.iter().enumerate() {
            let a = solver.nodes[link.a].id;
            let b = solver.nodes[link.b].id;
            out.push_str(&format!("{ts},{a},{b},{:.2}\n", base_rssi[li] - noise[li]));
        }
    }
    let mut ms = 2_000u64;
    while ms <= END_MS {
        let (targets, offline) = scenario_state(ms);
        let deltas = solver.simulate_link_deltas(&targets, 0.14, 0xCA5E_0002 + ms);
        for (li, link) in solver.links.iter().enumerate() {
            let a = solver.nodes[link.a].id;
            let b = solver.nodes[link.b].id;
            if offline.contains(&a) || offline.contains(&b) {
                continue;
            }
            out.push_str(&format!("{ms},{a},{b},{:.2}\n", base_rssi[li] - deltas[li]));
        }
        ms += STEP_MS;
    }
    Ok(out)
}

/// Interactive state machine for Case 002.
#[derive(Debug, Clone)]
pub struct HomeCase {
    scene: usize,
    misses: usize,
    /// Scenario floorplan & frames.
    pub scenario: FrontWindowScenario,
}

impl HomeCase {
    /// Open Case 002 with its generated RTI scenario.
    pub fn open() -> Result<Self, CoreError> {
        Ok(Self {
            scene: 0,
            misses: 0,
            scenario: generate_front_window_scenario()?,
        })
    }

    /// Current scene.
    #[must_use]
    pub fn scene(&self) -> &'static HomeScene {
        &HOME_SCENES[self.scene.min(HOME_SCENES.len() - 1)]
    }

    /// Classify what the player tapped at room coordinates `(x_m, y_m)` at time `ms`.
    #[must_use]
    pub fn who_at(&self, x_m: f32, y_m: f32, ms: u64) -> HomeSuspect {
        if let Some(n8) = self.scenario.floorplan.nodes.iter().find(|n| n.id == 8)
            && (35_000..=40_000).contains(&ms)
            && (x_m - n8.x_m).hypot(y_m - n8.y_m) <= 0.75
        {
            return HomeSuspect::DroppedNode;
        }
        if let Some(porch) = self
            .scenario
            .floorplan
            .zones
            .iter()
            .find(|z| z.outside_ring)
            && porch.contains(x_m, y_m)
        {
            return HomeSuspect::PorchBlindSpot;
        }
        let (targets, _) = scenario_state(ms);
        for t in targets {
            if (x_m - t.x_m).hypot(y_m - t.y_m) <= 0.90 {
                return if t.radius_m < 0.30 {
                    HomeSuspect::FastRunner
                } else {
                    HomeSuspect::SlowWalker
                };
            }
        }
        if let Some(living) = self
            .scenario
            .floorplan
            .zones
            .iter()
            .find(|z| z.name == "Living Room")
            && living.contains(x_m, y_m)
        {
            return HomeSuspect::QuietCouch;
        }
        HomeSuspect::Floor
    }

    /// Handle a tap on the floorplan. Returns narrator feedback when incorrect.
    pub fn tap(&mut self, who: HomeSuspect) -> Option<&'static str> {
        let HomeNeed::Tap(wanted) = self.scene().need else {
            return None;
        };
        if who == wanted {
            self.advance();
            return None;
        }
        self.misses += 1;
        Some(match who {
            HomeSuspect::FastRunner => "That's the fast, lighter shadow heading to the window.",
            HomeSuspect::SlowWalker => "That's the heavier, slower shadow from the Kitchen.",
            HomeSuspect::PorchBlindSpot => {
                "That's the Porch — outside the ring, so SeeFi is blind there."
            }
            HomeSuspect::DroppedNode => "That's node N8, which went offline for five seconds.",
            HomeSuspect::QuietCouch => "That's the Living Room. Quiet doesn't mean empty.",
            HomeSuspect::Floor => "Nothing there right now. Try the zone mentioned above.",
        })
    }

    /// Handle pressing a scene button.
    pub fn press(&mut self, button: usize) -> Option<&'static str> {
        match self.scene().need {
            HomeNeed::Button(right) if right == button => {
                self.advance();
                None
            }
            HomeNeed::Button(_) => Some("Not that button."),
            HomeNeed::Tap(_) => None,
        }
    }

    /// Skip the current tap clue and advance (accessibility helper).
    pub fn give_up(&mut self) -> Option<(f32, f32)> {
        let HomeNeed::Tap(wanted) = self.scene().need else {
            return None;
        };
        let at_ms = self.scene().at_ms;
        self.advance();
        match wanted {
            HomeSuspect::QuietCouch => Some((-2.4, -1.4)),
            HomeSuspect::PorchBlindSpot => Some((0.1, 3.5)),
            HomeSuspect::DroppedNode => self
                .scenario
                .floorplan
                .nodes
                .iter()
                .find(|n| n.id == 8)
                .map(|n| (n.x_m, n.y_m)),
            HomeSuspect::FastRunner => scenario_state(at_ms)
                .0
                .into_iter()
                .find(|t| t.radius_m < 0.30)
                .map(|t| (t.x_m, t.y_m)),
            HomeSuspect::SlowWalker => scenario_state(at_ms)
                .0
                .into_iter()
                .find(|t| t.radius_m >= 0.30)
                .map(|t| (t.x_m, t.y_m)),
            HomeSuspect::Floor => None,
        }
    }

    fn advance(&mut self) {
        self.misses = 0;
        self.scene = (self.scene + 1) % HOME_SCENES.len();
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::home_map::{ActivityEvent, home_map_plot_bounds};

    #[test]
    fn front_window_case_plays_through_and_targets_are_tappable() {
        let mut case = HomeCase::open().unwrap();
        assert!(case.scenario.frames.len() >= 45);
        assert!(
            case.scenario.activity.events.iter().any(|e| matches!(
                e,
                ActivityEvent::ZoneCrossed { to_zone, .. } if to_zone == "Front Window"
            )),
            "expected activity crossing into Front Window: {:?}",
            case.scenario.activity.events
        );
        assert!(
            case.scenario
                .activity
                .events
                .iter()
                .any(|e| matches!(e, ActivityEvent::CoverageDegraded { .. })),
            "expected coverage degraded event when node N8 drops"
        );

        let start = case.scene().text;
        for _ in 0..HOME_SCENES.len() {
            let scene = case.scene();
            match scene.need {
                HomeNeed::Button(b) => assert_eq!(case.press(b), None),
                HomeNeed::Tap(who) => {
                    // Check >= 100 tappable pixels at both desktop and mobile sizes.
                    for (w, h) in [(800u32, 600u32), (360u32, 520u32)] {
                        let bounds = home_map_plot_bounds(&case.scenario.floorplan, w, h);
                        let hits = (0..h)
                            .step_by(4)
                            .flat_map(|y| (0..w).step_by(4).map(move |x| (x, y)))
                            .filter(|&(x, y)| {
                                bounds
                                    .to_room_xy(x as f32, y as f32)
                                    .is_some_and(|(xm, ym)| case.who_at(xm, ym, scene.at_ms) == who)
                            })
                            .count();
                        assert!(
                            hits >= 100,
                            "{who:?} at {w}x{h} only had {hits} tappable spots"
                        );
                    }
                    assert!(case.tap(HomeSuspect::Floor).is_some());
                    assert_eq!(case.tap(who), None);
                }
            }
        }
        assert_eq!(case.scene().text, start);

        let csv = generate_front_window_mesh_csv().unwrap();
        assert!(csv.lines().count() > 2000);
    }
}
