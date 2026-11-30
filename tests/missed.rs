//! Seam 1, Missed half: a Popup that expires unseen is kept as a Missed
//! Notification, live and quiet, until the user shows it again or its
//! sender closes it.

use lucent::core::{Action, Button, CloseReason, Core, Effect, Event, Notification};

fn keeping_missed() -> Core {
    Core::new().keeping_missed(true)
}

fn message(summary: &str) -> Notification {
    Notification {
        app_name: "chat".into(),
        summary: summary.into(),
        actions: vec![Action {
            key: "default".into(),
            label: "Open".into(),
        }],
        ..Default::default()
    }
}

fn notify(core: &mut Core, n: Notification) -> u32 {
    match core.handle(Event::Notify(n)).first() {
        Some(Effect::Accepted(id)) => *id,
        other => panic!("expected an id, got {other:?}"),
    }
}

/// The ids in the last Stack a batch of effects shows.
fn stack_ids(effects: &[Effect]) -> Vec<u32> {
    effects
        .iter()
        .rev()
        .find_map(|e| match e {
            Effect::Stack(stack) => Some(stack.iter().map(|p| p.id).collect()),
            _ => None,
        })
        .expect("the Stack should change")
}

/// The last Missed count a batch of effects reports, if any.
fn missed(effects: &[Effect]) -> Option<usize> {
    effects.iter().rev().find_map(|e| match e {
        Effect::Missed(count) => Some(*count),
        _ => None,
    })
}

fn closes(effects: &[Effect]) -> Vec<(u32, CloseReason)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Closed { id, reason } => Some((*id, *reason)),
            _ => None,
        })
        .collect()
}

fn starts_idle(effects: &[Effect]) -> bool {
    effects
        .iter()
        .any(|e| matches!(e, Effect::StartIdleTimer { .. }))
}

#[test]
fn an_unseen_popup_that_expires_is_missed_not_closed() {
    let mut core = keeping_missed();
    let id = notify(&mut core, message("hi"));

    let effects = core.handle(Event::TimerFired(id));

    assert_eq!(stack_ids(&effects), []);
    assert_eq!(missed(&effects), Some(1));
    assert_eq!(closes(&effects), []);
    assert!(
        !starts_idle(&effects),
        "a Missed Notification keeps Lucent running"
    );
}

#[test]
fn without_keeping_missed_an_unseen_popup_still_expires() {
    let mut core = Core::new();
    let id = notify(&mut core, message("hi"));

    let effects = core.handle(Event::TimerFired(id));

    assert_eq!(missed(&effects), None);
    assert_eq!(closes(&effects), [(id, CloseReason::Expired)]);
}

#[test]
fn a_popup_the_pointer_rested_on_counts_as_seen_and_expires() {
    let mut core = keeping_missed();
    let id = notify(&mut core, message("hi"));
    core.handle(Event::HoverStart(id));
    core.handle(Event::HoverEnd(id));

    let effects = core.handle(Event::TimerFired(id));

    assert_eq!(missed(&effects), None);
    assert_eq!(closes(&effects), [(id, CloseReason::Expired)]);
}

#[test]
fn the_osd_is_never_missed() {
    let mut core = keeping_missed();
    let id = notify(
        &mut core,
        Notification {
            tag: Some("volume".into()),
            value: Some(40),
            ..Default::default()
        },
    );

    let effects = core.handle(Event::TimerFired(id));

    assert_eq!(missed(&effects), None);
    assert_eq!(closes(&effects), [(id, CloseReason::Expired)]);
}

#[test]
fn showing_the_missed_brings_them_back_newest_first_to_stay() {
    let mut core = keeping_missed();
    let first = notify(&mut core, message("first"));
    let second = notify(&mut core, message("second"));
    core.handle(Event::TimerFired(first));
    core.handle(Event::TimerFired(second));

    let effects = core.handle(Event::ShowMissed);

    assert_eq!(stack_ids(&effects), [second, first]);
    assert_eq!(missed(&effects), Some(0));
    let stack = effects
        .iter()
        .find_map(|e| match e {
            Effect::Stack(stack) => Some(stack.clone()),
            _ => None,
        })
        .unwrap();
    assert!(stack.iter().all(|p| p.timeout.is_none()), "{stack:?}");
    assert!(
        !effects
            .iter()
            .any(|e| matches!(e, Effect::StartTimer { .. })),
        "shown again, they stay until clicked"
    );
}

#[test]
fn a_missed_notification_shown_again_still_runs_its_default_action() {
    let mut core = keeping_missed();
    let id = notify(&mut core, message("hi"));
    core.handle(Event::TimerFired(id));
    core.handle(Event::ShowMissed);

    let effects = core.handle(Event::Click {
        id,
        button: Button::Left,
    });

    assert!(effects.contains(&Effect::ActionInvoked {
        id,
        key: "default".into(),
    }));
    assert_eq!(closes(&effects), [(id, CloseReason::Dismissed)]);
    assert!(starts_idle(&effects));
}

#[test]
fn the_sender_closing_a_missed_notification_takes_it_off_the_count() {
    let mut core = keeping_missed();
    let first = notify(&mut core, message("first"));
    let second = notify(&mut core, message("second"));
    core.handle(Event::TimerFired(first));
    core.handle(Event::TimerFired(second));

    let effects = core.handle(Event::Close(first));
    assert_eq!(missed(&effects), Some(1));
    assert_eq!(closes(&effects), [(first, CloseReason::Closed)]);
    assert!(!starts_idle(&effects));

    let effects = core.handle(Event::Close(second));
    assert_eq!(missed(&effects), Some(0));
    assert!(
        starts_idle(&effects),
        "nothing left: the idle grace period starts"
    );
}

#[test]
fn replacing_a_missed_notification_shows_it_afresh_under_its_id() {
    let mut core = keeping_missed();
    let id = notify(&mut core, message("hi"));
    core.handle(Event::TimerFired(id));

    let effects = core.handle(Event::Notify(Notification {
        replaces_id: id,
        ..message("hi again")
    }));

    assert_eq!(effects.first(), Some(&Effect::Accepted(id)));
    assert_eq!(stack_ids(&effects), [id]);
    assert_eq!(missed(&effects), Some(0));
    assert_eq!(closes(&effects), []);
}

#[test]
fn new_ids_skip_missed_notifications() {
    let mut core = keeping_missed();
    let id = notify(&mut core, message("missed"));
    core.handle(Event::TimerFired(id));

    // Numbering comes round to the Missed id again, as after it wraps.
    let mut core = core.resuming_after(id - 1);
    let next = notify(&mut core, message("next"));

    assert_eq!(next, id + 1);
}

#[test]
fn dismissing_every_popup_leaves_the_missed_alone() {
    let mut core = keeping_missed();
    let gone = notify(&mut core, message("missed"));
    core.handle(Event::TimerFired(gone));
    let shown = notify(&mut core, message("shown"));

    let effects = core.handle(Event::Click {
        id: shown,
        button: Button::Right,
    });
    assert_eq!(closes(&effects), [(shown, CloseReason::Dismissed)]);
    assert!(!starts_idle(&effects));

    // Still live, Actions and all.
    core.handle(Event::ShowMissed);
    let effects = core.handle(Event::Click {
        id: gone,
        button: Button::Left,
    });
    assert!(effects.contains(&Effect::ActionInvoked {
        id: gone,
        key: "default".into(),
    }));
}
