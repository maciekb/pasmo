use super::{Arc, ControlDocument, Preview, Profile, Replace, SavedProfile};

pub(super) fn needs_load_confirmation(
    has_draft: bool,
    current: &Profile,
    preview: &Profile,
    saved: &[SavedProfile],
) -> bool {
    has_draft
        || (current != preview
            && !saved.iter().any(|item| item.profile == *current)
            && *current != Profile::flat())
}

#[derive(Default)]
pub(crate) struct Target {
    pub applied: Option<(u64, Profile)>,
    pub control: Option<Arc<ControlDocument>>,
    pub hardware: bool,
}

impl Target {
    fn same_source(&self, other: &Self) -> bool {
        match (&self.control, &other.control) {
            (Some(old), Some(new)) => Arc::ptr_eq(old, new),
            (None, None) => true,
            _ => false,
        }
    }
}

// A rendered button belongs to one preview and one step of its confirmation.
// A new search can supersede a request without replacing a local preview.
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct LoadAction {
    epoch: u64,
    pub confirming: bool,
}

#[derive(Default)]
pub(super) struct PreviewState {
    target: Target,
    writable: bool,
    has_offline_draft: bool,
    preview: Option<Preview>,
    action: LoadAction,
    generation: u64,
}

pub(super) enum Event<'a> {
    Enter { draft: bool },
    Configure { target: Target, writable: bool },
    Show(Preview),
    Clear,
    Cancel,
    Deleted(usize),
    Load(LoadAction, &'a [SavedProfile]),
}

pub(super) enum Effect {
    None,
    Reset { keep_name: bool },
    Ask,
    Replace(Replace),
}

impl PreviewState {
    pub fn target(&self) -> &Target {
        &self.target
    }

    pub fn can_replace(&self) -> bool {
        self.target.applied.is_some() && self.writable
    }

    pub fn has_offline_draft(&self) -> bool {
        self.has_offline_draft
    }

    pub fn preview(&self) -> Option<&Preview> {
        self.preview.as_ref()
    }

    pub fn set_reveal(&mut self, reveal: bool) {
        if let Some(preview) = &mut self.preview {
            preview.reveal = reveal;
        }
    }

    pub fn action(&self) -> LoadAction {
        self.action
    }

    pub fn begin_request(&mut self) -> u64 {
        self.reset_action();
        self.generation = self.generation.wrapping_add(1);
        self.generation
    }

    pub fn finish_import<E>(&mut self, imported: Result<Preview, E>) -> Result<(), E> {
        self.transition(Event::Show(imported?));
        Ok(())
    }

    pub fn accepts(&self, generation: u64) -> bool {
        self.generation == generation
    }

    fn reset_action(&mut self) {
        self.action.epoch = self.action.epoch.wrapping_add(1);
        self.action.confirming = false;
    }

    pub fn transition(&mut self, event: Event<'_>) -> Effect {
        match event {
            Event::Enter { draft } => {
                self.has_offline_draft = draft;
                self.reset_action();
            }
            Event::Configure { target, writable } => {
                let same_source = self.target.same_source(&target);
                let changed = !same_source
                    || self.target.applied != target.applied
                    || self.target.hardware != target.hardware;
                if !changed && self.writable == writable {
                    return Effect::None;
                }
                // A scan locks the editor without reloading its text.
                if changed {
                    self.has_offline_draft = false;
                }
                let keep_name = self.preview.is_none() && target.control.is_some() && same_source;
                self.target = target;
                self.writable = writable;
                self.preview = None;
                self.begin_request();
                return Effect::Reset { keep_name };
            }
            Event::Show(preview) => {
                self.begin_request();
                self.preview = Some(preview);
            }
            Event::Clear => {
                self.preview = None;
                self.reset_action();
            }
            Event::Cancel => self.reset_action(),
            Event::Deleted(index) => {
                self.preview = self.preview.take().and_then(|p| p.after_delete(index));
                if self.preview.is_none() {
                    self.reset_action();
                }
            }
            Event::Load(action, saved) => {
                if action != self.action || !self.writable {
                    return Effect::None;
                }
                let (Some((stamp, current)), Some(preview)) = (&self.target.applied, &self.preview)
                else {
                    return Effect::None;
                };
                if !action.confirming
                    && (self.target.hardware
                        || needs_load_confirmation(
                            self.has_offline_draft,
                            current,
                            &preview.profile,
                            saved,
                        ))
                {
                    self.action.confirming = true;
                    return Effect::Ask;
                }
                let replace = Replace {
                    stamp: *stamp,
                    profile: preview.profile.clone(),
                    control: if self.target.hardware {
                        None
                    } else {
                        preview.control.clone()
                    },
                };
                self.reset_action();
                return Effect::Replace(replace);
            }
        }
        Effect::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTROL: &[u8] =
        include_bytes!("../../../pasmo-core/src/testdata/edition-xs-control.xml");
    const DSP: &[u8] = include_bytes!("../../../pasmo-core/src/testdata/k19-audio-vault.xml");

    fn offline(writable: bool) -> Event<'static> {
        Event::Configure {
            target: Target {
                applied: Some((0, Profile::flat())),
                ..Target::default()
            },
            writable,
        }
    }

    // The offline draft regression in Development applies on either side of scan completion.
    #[test]
    fn scan_preserves_the_entry_draft_but_invalidates_the_preview() {
        for draft in [false, true] {
            for writable in [false, true] {
                let mut state = PreviewState::default();
                state.transition(offline(writable));
                state.transition(Event::Enter { draft });
                let request = state.begin_request();
                assert!(state.accepts(request));
                assert!(matches!(
                    state.transition(Event::Show(Preview::new(Profile::flat()))),
                    Effect::None
                ));
                assert!(!state.accepts(request));
                state.transition(offline(writable));
                assert!(state.preview().is_some());
                if !writable {
                    assert!(matches!(
                        state.transition(Event::Load(state.action(), &[])),
                        Effect::None
                    ));
                }
                let pending = state.begin_request();
                state.transition(offline(!writable));
                assert!(!state.accepts(pending));
                assert!(state.preview().is_none());
                state.transition(offline(true));
                state.transition(Event::Show(Preview::new(Profile::flat())));
                let decision = state.transition(Event::Load(state.action(), &[]));
                assert!(matches!(
                    (draft, decision),
                    (true, Effect::Ask) | (false, Effect::Replace(_))
                ));
            }
        }
    }

    // Architecture: matching curves do not identify a Control document or authorize replacement.
    #[test]
    fn only_the_current_warning_can_authorize_its_preview() {
        #[derive(Clone, Copy, Debug)]
        enum Step {
            Reopen,
            Cancel,
            AnotherFile,
            Scan,
            FailedImport,
            Close,
        }
        use Step::*;
        let steps = [Reopen, Cancel, AnotherFile, Scan, FailedImport, Close];
        for first in steps {
            for second in steps {
                let mut state = PreviewState::default();
                state.transition(offline(true));
                state.transition(Event::Enter { draft: true });
                let original = Preview::import(CONTROL, Some("original.xml".into()));
                let mut source = original.as_ref().unwrap().control.clone().unwrap();
                state.finish_import(original).unwrap();
                let mut stale = Vec::new();
                for step in [first, second] {
                    let load = state.action();
                    assert!(matches!(
                        state.transition(Event::Load(load, &[])),
                        Effect::Ask
                    ));
                    stale.push(state.action());
                    match step {
                        Reopen => {
                            state.transition(Event::Enter { draft: true });
                        }
                        Cancel => {
                            state.transition(Event::Cancel);
                        }
                        FailedImport => {
                            let late = state.begin_request();
                            let import = state.begin_request();
                            assert!(!state.accepts(late));
                            assert!(state.accepts(import));
                            let rejected = Preview::import(DSP, Some("k19.xml".into()));
                            assert!(matches!(
                                state.finish_import(rejected),
                                Err(pasmo_core::profiles::ImportError::Dsp)
                            ));
                            assert!(state.has_offline_draft());
                            let active = state.preview().unwrap().control.as_ref().unwrap();
                            assert!(Arc::ptr_eq(active, &source));
                        }
                        Scan | Close | AnotherFile => {
                            if matches!(step, Scan) {
                                state.transition(offline(false));
                                state.transition(offline(true));
                            } else if matches!(step, Close) {
                                state.transition(Event::Clear);
                            }
                            let next = Preview::import(CONTROL, Some("copy.xml".into())).unwrap();
                            source = next.control.clone().unwrap();
                            state.transition(Event::Show(next));
                        }
                    }
                    assert!(!state.action().confirming, "{step:?}");
                    assert!(matches!(
                        state.transition(Event::Load(load, &[])),
                        Effect::None
                    ));
                }
                assert!(matches!(
                    state.transition(Event::Load(state.action(), &[])),
                    Effect::Ask
                ));
                for old in stale {
                    assert!(
                        matches!(state.transition(Event::Load(old, &[])), Effect::None),
                        "{first:?}, {second:?}"
                    );
                }
                let confirm = state.action();
                let Effect::Replace(replace) = state.transition(Event::Load(confirm, &[])) else {
                    panic!("current confirmation rejected")
                };
                assert!(Arc::ptr_eq(&source, &replace.control.unwrap()));
                assert!(matches!(
                    state.transition(Event::Load(confirm, &[])),
                    Effect::None
                ));
            }
        }
    }

    // Architecture: both the applied source and the device revision identify the target.
    #[test]
    fn changing_the_target_revokes_pending_actions_and_results() {
        for hardware in [false, true] {
            let applied = Preview::import(CONTROL, None).unwrap();
            let target = |revision, control| Event::Configure {
                target: Target {
                    applied: Some((revision, applied.profile.clone())),
                    control,
                    hardware,
                },
                writable: true,
            };
            let mut state = PreviewState::default();
            let (before, after) = if hardware {
                (target(1, None), target(2, None))
            } else {
                (
                    target(0, applied.control.clone()),
                    target(0, Preview::import(CONTROL, None).unwrap().control),
                )
            };
            state.transition(before);
            let show = || {
                Event::Show(if hardware {
                    Preview::import(CONTROL, None).unwrap()
                } else {
                    Preview::new(Profile::flat())
                })
            };
            assert!(matches!(state.transition(show()), Effect::None));
            let pending = state.begin_request();
            assert!(matches!(
                state.transition(Event::Load(state.action(), &[])),
                Effect::Ask
            ));
            let old = state.action();
            state.transition(after);
            assert!(!state.accepts(pending));
            assert!(state.preview().is_none());
            state.transition(show());
            assert!(matches!(
                state.transition(Event::Load(state.action(), &[])),
                Effect::Ask
            ));
            assert!(matches!(
                state.transition(Event::Load(old, &[])),
                Effect::None
            ));
            let Effect::Replace(event) = state.transition(Event::Load(state.action(), &[])) else {
                panic!("expected replacement")
            };
            assert_eq!(event.stamp, if hardware { 2 } else { 0 });
            assert!(event.control.is_none());
        }
    }
}
