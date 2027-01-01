//! Session impl split (engineering batch A): p1.
use super::*;

impl Session {
    /// Set the selected clip's compositing opacity (one undo
    /// step; no-op when unchanged so slider drags that return to
    /// the start do not dirty the project).
    pub fn set_selected_opacity(&mut self, opacity: f64) -> Result<bool, String> {
        self.ensure_selected_unlocked()?;
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let opacity = opacity.clamp(0.0, 1.0);
        if (opacity - clip.opacity).abs() < 1e-9 {
            return Ok(false);
        }
        // Slider drag: coalesce rapid edits on the same clip
        // into the existing undo step (live preview, one undo).
        let now = Instant::now();
        let coalesce = self
            .last_opacity_edit
            .map(|(id, at)| {
                id == clip.id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self
                .editor
                .amend_last_set_opacity(timeline_id, clip.id, opacity)
        {
            self.last_opacity_edit = Some((clip.id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_opacity_edit = Some((clip.id, now));
        self.editor
            .execute(Command::SetOpacity {
                timeline_id,
                clip_id: clip.id,
                old_opacity: clip.opacity,
                new_opacity: opacity,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Replace the selected clip's P1 state through the command
    /// layer (one undo step; rapid slider edits on the same clip
    /// coalesce into the existing step, like the opacity slider).
    /// No-op when unchanged.
    pub(crate) fn update_selected_p1(&mut self, new_state: ClipP1) -> Result<bool, String> {
        self.ensure_selected_unlocked()?;
        let timeline_id = self.timeline_id()?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if clip.p1 == new_state {
            return Ok(false);
        }
        new_state
            .validate(clip.duration_secs)
            .map_err(|e| e.to_string())?;
        let now = Instant::now();
        let coalesce = self
            .last_p1_edit
            .map(|(id, at)| {
                id == clip.id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self
                .editor
                .amend_last_update_clip_p1(timeline_id, clip.id, new_state.clone())
        {
            self.last_p1_edit = Some((clip.id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_p1_edit = Some((clip.id, now));
        self.editor
            .execute(Command::UpdateClipP1 {
                timeline_id,
                clip_id: clip.id,
                old: clip.p1.clone(),
                new: new_state,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Playhead position as a fraction of the selected clip
    /// (clamped), the keyframe coordinate.
    pub(crate) fn selected_playhead_fraction(&self, clip: &Clip) -> f64 {
        if clip.duration_secs > 0.0 {
            ((self.playhead_secs - clip.start_secs) / clip.duration_secs).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Evaluated properties of the selected clip at the playhead
    /// (what the property sliders display).
    pub fn selected_evaluated(&self) -> Option<strandcut_core::EvaluatedProps> {
        let (_, clip) = self.selected_clip()?;
        Some(clip.evaluated_at(self.playhead_secs))
    }

    /// Add (or replace) a keyframe for `property` at the
    /// playhead, capturing the currently evaluated value so the
    /// picture does not jump. One undo step.
    pub fn add_keyframe_at_playhead(&mut self, property: KeyframeProperty) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let fraction = self.selected_playhead_fraction(&clip);
        let evaluated = clip.evaluated_at(self.playhead_secs);
        let value = match property {
            KeyframeProperty::Opacity => evaluated.opacity,
            KeyframeProperty::Scale => evaluated.scale,
            KeyframeProperty::OffsetX => evaluated.offset_x,
            KeyframeProperty::OffsetY => evaluated.offset_y,
            KeyframeProperty::Volume => evaluated.volume,
            KeyframeProperty::Speed => evaluated.speed,
        };
        let mut state = clip.p1.clone();
        // Preserve the easing of a keyframe being replaced.
        let existing = state
            .keyframes
            .track(property)
            .iter()
            .find(|k| (k.fraction - fraction).abs() < 1e-6)
            .copied();
        state.keyframes.upsert(
            property,
            Keyframe {
                fraction,
                value,
                easing: existing.map(|k| k.easing).unwrap_or_default(),
                bezier: existing.and_then(|k| k.bezier),
            },
        );
        self.update_selected_p1(state)
    }

    /// Delete the keyframe for `property` nearest the playhead
    /// (within 2% of clip duration). One undo step.
    pub fn delete_keyframe_near_playhead(
        &mut self,
        property: KeyframeProperty,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let fraction = self.selected_playhead_fraction(&clip);
        let nearest = clip
            .p1
            .keyframes
            .track(property)
            .iter()
            .min_by(|a, b| {
                (a.fraction - fraction)
                    .abs()
                    .total_cmp(&(b.fraction - fraction).abs())
            })
            .map(|k| k.fraction)
            .filter(|f| (f - fraction).abs() <= 0.02);
        let Some(fraction) = nearest else {
            return Ok(false);
        };
        let mut state = clip.p1.clone();
        state.keyframes.remove_at(property, fraction);
        self.update_selected_p1(state)
    }

    /// Delete keyframes across all properties on `clip_id` at `fraction`
    /// (unified timeline delete when a track diamond is selected).
    /// One undo step.
    pub fn delete_keyframes_at(&mut self, clip_id: ClipId, fraction: f64) -> Result<bool, String> {
        let clip = {
            let timeline = self
                .editor
                .project
                .active_timeline()
                .map_err(|e| e.to_string())?;
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            clip.clone()
        };
        let mut state = clip.p1.clone();
        let mut removed = false;
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            let matching: Vec<f64> = state
                .keyframes
                .track(property)
                .iter()
                .filter(|k| (k.fraction - fraction).abs() <= 0.005)
                .map(|k| k.fraction)
                .collect();
            for f in matching {
                state.keyframes.remove_at(property, f);
                removed = true;
            }
        }
        if !removed {
            return Ok(false);
        }
        self.selected_clip = Some(clip_id);
        self.update_selected_p1(state)
    }

    /// Select a clip by id and return its `(start_secs, duration_secs)`
    /// for jumping the playhead to a clicked keyframe diamond.
    pub fn select_clip_by_id(&mut self, clip_id: ClipId) -> Option<(f64, f64)> {
        let timeline = self.editor.project.active_timeline().ok()?;
        let (_, clip) = timeline.find_clip(clip_id).ok()?;
        let span = (clip.start_secs, clip.duration_secs);
        self.selected_clip = Some(clip_id);
        Some(span)
    }

    /// Move all property keyframes on `clip_id` at `old_frac` to `new_frac`
    /// (preserving value, easing, and bezier handles). One undo step.
    pub fn move_keyframes_at(
        &mut self,
        clip_id: ClipId,
        old_frac: f64,
        new_frac: f64,
    ) -> Result<bool, String> {
        let target = new_frac.clamp(0.0, 1.0);
        if (target - old_frac).abs() < 1e-4 {
            return Ok(false);
        }
        let clip = {
            let timeline = self
                .editor
                .project
                .active_timeline()
                .map_err(|e| e.to_string())?;
            let (_, clip) = timeline.find_clip(clip_id).map_err(|e| e.to_string())?;
            clip.clone()
        };
        let mut state = clip.p1.clone();
        let mut moved = false;
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            let matching: Vec<Keyframe> = state
                .keyframes
                .track(property)
                .iter()
                .filter(|k| (k.fraction - old_frac).abs() <= 0.005)
                .copied()
                .collect();
            for mut kf in matching {
                state.keyframes.remove_at(property, kf.fraction);
                kf.fraction = target;
                state.keyframes.upsert(property, kf);
                moved = true;
            }
        }
        if !moved {
            return Ok(false);
        }
        self.selected_clip = Some(clip_id);
        self.update_selected_p1(state)
    }

    /// Return the previous (`dir < 0`) or next (`dir > 0`) unique keyframe
    /// fraction on `clip_id` relative to `current_frac`.
    pub fn step_keyframe(
        &self,
        clip_id: ClipId,
        current_frac: f64,
        dir: i32,
    ) -> Option<(f64, f64, f64)> {
        let timeline = self.editor.project.active_timeline().ok()?;
        let (_, clip) = timeline.find_clip(clip_id).ok()?;
        let mut fracs: Vec<f64> = Vec::new();
        for property in [
            KeyframeProperty::Opacity,
            KeyframeProperty::Scale,
            KeyframeProperty::OffsetX,
            KeyframeProperty::OffsetY,
            KeyframeProperty::Volume,
            KeyframeProperty::Speed,
        ] {
            for kf in clip.p1.keyframes.track(property) {
                if !fracs.iter().any(|f| (f - kf.fraction).abs() < 1e-4) {
                    fracs.push(kf.fraction);
                }
            }
        }
        fracs.sort_by(|a, b| a.total_cmp(b));
        let target = if dir < 0 {
            fracs.into_iter().rev().find(|f| *f < current_frac - 0.005)
        } else {
            fracs.into_iter().find(|f| *f > current_frac + 0.005)
        }?;
        Some((clip.start_secs, clip.duration_secs, target))
    }

    /// Clear the current clip selection.
    pub fn clear_selection(&mut self) {
        self.selected_clip = None;
    }

    /// Set an animatable property from a slider. When the
    /// property has keyframes (or has no static field: scale /
    /// offsets), the edit writes the keyframe at the playhead
    /// fraction; otherwise it edits the static value (opacity
    /// via its own command, volume via P1 state).
    pub fn set_selected_property(
        &mut self,
        property: KeyframeProperty,
        value: f64,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let (min, max) = property.value_range();
        let value = value.clamp(min, max);
        let has_keyframes = !clip.p1.keyframes.track(property).is_empty();
        match property {
            KeyframeProperty::Opacity if !has_keyframes => self.set_selected_opacity(value),
            KeyframeProperty::Volume if !has_keyframes => {
                let mut state = clip.p1.clone();
                state.volume = value;
                self.update_selected_p1(state)
            }
            _ => {
                let fraction = self.selected_playhead_fraction(&clip);
                let mut state = clip.p1.clone();
                let existing = state
                    .keyframes
                    .track(property)
                    .iter()
                    .find(|k| (k.fraction - fraction).abs() < 1e-6)
                    .copied();
                state.keyframes.upsert(
                    property,
                    Keyframe {
                        fraction,
                        value,
                        easing: existing.map(|k| k.easing).unwrap_or_default(),
                        bezier: existing.and_then(|k| k.bezier),
                    },
                );
                self.update_selected_p1(state)
            }
        }
    }

    /// Append an effect (neutral value) to the selected clip's
    /// chain. One undo step.
    pub fn add_effect(&mut self, kind: EffectKind) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        state.effects.push(Effect::new(kind));
        self.update_selected_p1(state)
    }

    /// Remove effect `index` from the selected clip's chain.
    pub fn remove_effect(&mut self, index: usize) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if index >= clip.p1.effects.len() {
            return Ok(false);
        }
        let mut state = clip.p1.clone();
        state.effects.remove(index);
        self.update_selected_p1(state)
    }

    /// Set effect `index`'s value and/or enabled flag (slider
    /// drags coalesce into one undo step).
    pub fn set_effect(
        &mut self,
        index: usize,
        value: Option<f64>,
        enabled: Option<bool>,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let Some(effect) = clip.p1.effects.get(index) else {
            return Ok(false);
        };
        let (min, max) = effect.kind.value_range();
        let mut state = clip.p1.clone();
        if let Some(value) = value {
            state.effects[index].set_param(0, value.clamp(min, max));
        }
        if let Some(enabled) = enabled {
            state.effects[index].enabled = enabled;
        }
        self.update_selected_p1(state)
    }

    /// Set one parameter of effect `index` (definition-table
    /// order; slider drags coalesce). Out-of-table indices
    /// are a no-op returning false.
    pub fn set_effect_param(
        &mut self,
        index: usize,
        param_index: usize,
        value: f64,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let Some(effect) = clip.p1.effects.get(index) else {
            return Ok(false);
        };
        let Some(def) = effect.kind.def().params.get(param_index) else {
            return Ok(false);
        };
        let value = value.clamp(def.min, def.max);
        let mut state = clip.p1.clone();
        state.effects[index].set_param(param_index, value);
        self.update_selected_p1(state)
    }

    /// Index of the first effect of `kind` on the selected
    /// clip (the instance the color workspace sections edit).
    pub fn color_effect_index(&self, kind: EffectKind) -> Option<usize> {
        let (_, clip) = self.selected_clip()?;
        clip.p1.effects.iter().position(|e| e.kind == kind)
    }

    /// The first effect of `kind` on the selected clip.
    pub fn color_effect(&self, kind: EffectKind) -> Option<Effect> {
        let (_, clip) = self.selected_clip()?;
        clip.p1.effects.iter().find(|e| e.kind == kind).cloned()
    }

    /// Mutate the first effect of `kind` on the selected
    /// clip, creating it (neutral) first when missing — the
    /// color-section edit path. One undo step (coalesced
    /// for slider drags via update_selected_p1).
    pub(crate) fn update_color_effect(
        &mut self,
        kind: EffectKind,
        mutate: impl FnOnce(&mut Effect),
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        let index = match state.effects.iter().position(|e| e.kind == kind) {
            Some(index) => index,
            None => {
                state.effects.push(Effect::new(kind));
                state.effects.len() - 1
            }
        };
        mutate(&mut state.effects[index]);
        self.update_selected_p1(state)
    }

    /// Set a color-section parameter (creates the effect
    /// when the section is first touched).
    pub fn set_color_param(
        &mut self,
        kind: EffectKind,
        param_index: usize,
        value: f64,
    ) -> Result<bool, String> {
        let Some(def) = kind.def().params.get(param_index) else {
            return Ok(false);
        };
        let value = value.clamp(def.min, def.max);
        self.update_color_effect(kind, |effect| effect.set_param(param_index, value))
    }

    /// Enable/disable a color section's effect (creates it
    /// neutral when missing and enabling).
    pub fn set_color_enabled(&mut self, kind: EffectKind, enabled: bool) -> Result<bool, String> {
        if !enabled && self.color_effect_index(kind).is_none() {
            return Ok(false);
        }
        self.update_color_effect(kind, |effect| effect.enabled = enabled)
    }

    /// Remove the first effect of `kind` (color-section
    /// reset). False when there is none.
    pub fn remove_color_effect(&mut self, kind: EffectKind) -> Result<bool, String> {
        match self.color_effect_index(kind) {
            Some(index) => self.remove_effect(index),
            None => Ok(false),
        }
    }

    /// Point the selected clip's LUT effect at a `.cube`
    /// file (created when missing). The file is parsed up
    /// front so a bad LUT fails here with an explicit
    /// error instead of at export time.
    pub fn set_color_lut(&mut self, path: &Path) -> Result<bool, String> {
        strandcut_media::compose::load_cube_lut(path)?;
        let path = path.to_string_lossy().into_owned();
        self.update_color_effect(EffectKind::Lut, |effect| {
            effect.lut_path = Some(path);
            effect.enabled = true;
        })
    }

    /// Clear the selected clip's LUT path (the effect stays
    /// in the chain, inactive). False when there is no LUT
    /// effect or no path to clear.
    pub fn clear_color_lut(&mut self) -> Result<bool, String> {
        match self.color_effect(EffectKind::Lut) {
            Some(effect) if effect.lut_path.is_some() => {
                self.update_color_effect(EffectKind::Lut, |effect| {
                    effect.lut_path = None;
                })
            }
            _ => Ok(false),
        }
    }

    /// Append a LUT effect for a chosen `.cube` file
    /// (effects-browser path; always a new chain entry).
    /// Parses the file first, like `set_color_lut`.
    pub fn add_lut_effect(&mut self, path: &Path) -> Result<bool, String> {
        strandcut_media::compose::load_cube_lut(path)?;
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        let mut effect = Effect::new(EffectKind::Lut);
        effect.lut_path = Some(path.to_string_lossy().into_owned());
        state.effects.push(effect);
        self.update_selected_p1(state)
    }

    /// The selected clip's curve set (identity when no
    /// Curves effect exists yet).
    pub fn selected_curve(&self) -> CurveSet {
        self.color_effect(EffectKind::Curves)
            .and_then(|effect| effect.curve)
            .unwrap_or_default()
    }

    /// Replace one curve channel's points (curve editor
    /// drag/add/delete all funnel here). Points are sorted
    /// and clamped; an identity channel stores empty.
    pub fn set_curve_channel(
        &mut self,
        channel: usize,
        points: Vec<(f64, f64)>,
    ) -> Result<bool, String> {
        let mut points: Vec<(f64, f64)> = points
            .into_iter()
            .map(|(x, y)| (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)))
            .collect();
        points.sort_by(|a, b| a.0.total_cmp(&b.0));
        points.dedup_by(|a, b| (a.0 - b.0).abs() < 1e-9);
        if points.len() < 2 {
            points = Vec::new();
        }
        self.update_color_effect(EffectKind::Curves, |effect| {
            let curve = effect.curve.get_or_insert_with(CurveSet::default);
            *curve.channel_mut(channel) = points;
        })
    }

    /// The keyframe of `property` nearest the playhead
    /// (within 2% of clip duration, like delete), with its
    /// easing/handles — what the easing selector edits.
    pub fn selected_keyframe_easing(
        &self,
        property: KeyframeProperty,
    ) -> Option<(f64, Easing, Option<[f64; 4]>)> {
        let (_, clip) = self.selected_clip()?;
        let fraction = self.selected_playhead_fraction(&clip);
        clip.p1
            .keyframes
            .track(property)
            .iter()
            .min_by(|a, b| {
                (a.fraction - fraction)
                    .abs()
                    .total_cmp(&(b.fraction - fraction).abs())
            })
            .filter(|k| (k.fraction - fraction).abs() <= 0.02)
            .map(|k| (k.fraction, k.easing, k.bezier))
    }

    /// Set easing (+ bezier handles) on the keyframe of
    /// `property` nearest the playhead. False when there is
    /// no keyframe near the playhead.
    pub fn set_keyframe_easing(
        &mut self,
        property: KeyframeProperty,
        easing: Easing,
        bezier: Option<[f64; 4]>,
    ) -> Result<bool, String> {
        let Some((fraction, _, _)) = self.selected_keyframe_easing(property) else {
            return Ok(false);
        };
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        let mut state = clip.p1.clone();
        if let Some(keyframe) = state
            .keyframes
            .track_mut(property)
            .iter_mut()
            .find(|k| (k.fraction - fraction).abs() < 1e-9)
        {
            keyframe.easing = easing;
            keyframe.bezier = if easing == Easing::Bezier {
                Some(bezier.unwrap_or(strandcut_core::BEZIER_DEFAULT_HANDLES))
            } else {
                bezier
            };
        }
        self.update_selected_p1(state)
    }

    /// Set a track's mixer state (gain linear, pan, solo)
    /// as one undo step; fader/pan drags coalesce like the
    /// other sliders. Returns false when unchanged.
    pub fn set_track_mix(
        &mut self,
        track_index: usize,
        gain: f64,
        pan: f64,
        solo: bool,
    ) -> Result<bool, String> {
        let timeline_id = self.timeline_id()?;
        let track = self
            .editor
            .project
            .active_timeline()
            .map_err(|e| e.to_string())?
            .tracks
            .get(track_index)
            .ok_or_else(|| format!("no track at index {track_index}"))?;
        let old = (track.gain, track.pan, track.solo);
        let track_id = track.id;
        let new = (
            gain.clamp(0.0, strandcut_core::TRACK_GAIN_MAX),
            pan.clamp(-1.0, 1.0),
            solo,
        );
        if old == new {
            return Ok(false);
        }
        let now = Instant::now();
        let coalesce = self
            .last_mix_edit
            .map(|(id, at)| {
                id == track_id && now.duration_since(at) < std::time::Duration::from_millis(1500)
            })
            .unwrap_or(false);
        if coalesce
            && self
                .editor
                .amend_last_set_track_mix(timeline_id, track_id, new)
        {
            self.last_mix_edit = Some((track_id, now));
            self.mark_dirty();
            return Ok(true);
        }
        self.last_mix_edit = Some((track_id, now));
        self.editor
            .execute(Command::SetTrackMix {
                timeline_id,
                track_id,
                old,
                new,
            })
            .map_err(|e| e.to_string())?;
        self.mark_dirty();
        Ok(true)
    }

    /// Set or clear the selected clip's transition-in. Setting
    /// requires an adjacent previous clip on the same track
    /// (ending exactly at this clip's start) and a duration
    /// fitting both clips; otherwise an explanatory error and
    /// no change. One undo step.
    pub fn set_selected_transition(
        &mut self,
        transition: Option<Transition>,
    ) -> Result<bool, String> {
        let (_, clip) = self
            .selected_clip()
            .ok_or_else(|| "no clip selected".to_string())?;
        if let Some(transition) = transition {
            let timeline = self
                .editor
                .project
                .active_timeline()
                .map_err(|e| e.to_string())?;
            let (track_id, _) = timeline.find_clip(clip.id).map_err(|e| e.to_string())?;
            let track = timeline.track(track_id).map_err(|e| e.to_string())?;
            let sorted = track.clips_sorted();
            let previous = sorted
                .iter()
                .filter(|c| c.id != clip.id && c.end_secs() <= clip.start_secs + 0.001)
                .max_by(|a, b| a.end_secs().total_cmp(&b.end_secs()))
                .copied();
            match previous {
                Some(previous) if (previous.end_secs() - clip.start_secs).abs() <= 0.001 => {
                    if transition.duration_secs > previous.duration_secs + 1e-9 {
                        return Err(format!(
                            "transition {:.2}s is longer than the previous clip ({:.2}s)",
                            transition.duration_secs, previous.duration_secs
                        ));
                    }
                }
                _ => {
                    return Err(
                        "transition needs a previous clip ending exactly at this clip's start"
                            .to_string(),
                    );
                }
            }
        }
        let mut state = clip.p1.clone();
        state.transition_in = transition;
        self.update_selected_p1(state)
    }

    /// Convenience for the GUI transition buttons.
    pub fn set_selected_transition_kind(
        &mut self,
        kind: Option<TransitionKind>,
        duration_secs: f64,
    ) -> Result<bool, String> {
        self.set_selected_transition(kind.map(|kind| Transition {
            kind,
            duration_secs,
        }))
    }
}
