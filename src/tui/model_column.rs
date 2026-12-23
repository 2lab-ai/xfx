//! `/model`'s inline column picker: the model, then its reasoning effort,
//! then its speed, chosen under the composer as they are typed.
//!
//! Upstream's (`src/core/app/input_completion_runtime.zig` and
//! `src/core/input/picker_columns.zig`, fx v0.0.21): typing `/model ` opens a
//! column of the catalog's models **under the argument**
//! (`fx-model-40x120-space`), the text after it searches them as the menu does
//! ([`super::model_search`]), Enter on a model opens a second column under the
//! next token -- `default`, then the levels the catalog lists for that model,
//! in its order (`fx-model-40x120-gpt-enter`) -- and Enter there opens a
//! third, the speed -- `normal`, then `fast` and `ultrafast` where the model
//! offers them -- for a model that offers either, or makes the change. A model
//! with no levels and a speed goes straight to the speeds, the composer
//! reading `/model <id> default `, and one with neither is taken at once. Left
//! steps back a column; Tab writes the marked row into the composer; Escape
//! puts the column away until the text changes.
//!
//! **The text is the only record of what was picked** ([`Column::query`],
//! `modelPlace`): a word counts as picked when it names an option of its
//! column and a blank follows it, so every edit -- typed, pasted, erased,
//! undone -- shows the column its text names. What the column remembers is the
//! little the text cannot say: the value the arrows moved to in each column,
//! kept as the value and not as a row, so a filter never moves the mark to
//! another one.
//!
//! Each column starts on what is in use, and an Enter that changes nothing
//! keeps it. The footer previews the model picked, the level Enter would take
//! and -- in the speed column alone -- the speed Enter would take: a speed
//! nobody has chosen is not shown as chosen.
//!
//! # `/effort `, the effort column on its own
//!
//! An `/effort ` line opens the effort column too ([`Command::Effort`]): the
//! levels of **the model in force**, the same `/effort`'s menu and argument
//! take ([`super::effort_menu::offered`]). It is one column with no other:
//! Left is the caret's, a space is text, Tab writes `/effort <level>`, and
//! Enter applies the level -- or, with none to apply, leaves the line to the
//! `/effort` command, which says why (`submitEffortPicker`). A model with no
//! levels has no column at all, though the line is still the column's.

use crate::provider::effort::{Effort, Speed};
use crate::provider::model::CatalogEntry;

use super::effort_menu;
use super::model_search;
use super::picker::{advanced, edge_start, ellipsized};
use super::theme::Palette;

/// What a `/model` line begins with once it has an argument
/// (`rawModelPickerQuery`, `picker_state.zig:244-249`): matched ignoring case,
/// after any leading blanks.
const PREFIX: &str = "/model ";

/// What an `/effort` line begins with once it has an argument
/// (`effort_prefix`, `picker_state.zig:52@481104fd`), read the same way --
/// and first (`:302`).
pub(crate) const EFFORT_PREFIX: &str = "/effort ";

/// The most rows the column shows at once (`default_max_picker_rows`,
/// `list_window.zig:3`).
pub(crate) const MOST_ROWS: u16 = 6;

/// The most models one filter lists (`modelPickerCompletions` fills a
/// 32-slot buffer, `input_completion_runtime.zig:1029`).
const MOST_MODELS: usize = 32;

/// Which column is open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Stage {
    /// The models, filtered by everything after `/model `.
    #[default]
    Model,
    /// The pending model's reasoning levels, filtered by the next token.
    Effort,
    /// The pending model's speeds, filtered by the token after the level.
    Speed,
}

/// The command a column's line belongs to (`ModelPickerCommand`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    /// A `/model` line: the models, then the picked one's later columns.
    Model,
    /// An `/effort` line: the levels of the model in force.
    Effort,
}

/// What the session runs at, which each column starts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InUse<'a> {
    /// The model in force, as the session names it.
    pub(crate) model: &'a str,
    pub(crate) effort: &'a Effort,
    pub(crate) speed: Speed,
}

/// The composer, read as the column reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Query<'a> {
    pub(crate) stage: Stage,
    /// Which command's line it is.
    pub(crate) command: Command,
    /// The text the open column is filtered by.
    pub(crate) query: &'a str,
    /// Where that text starts in the composer, in bytes: the column is drawn
    /// under it.
    pub(crate) token_start: usize,
    /// The catalog id the text picked, in the later columns of `/model`.
    pub(crate) model: Option<&'a str>,
    /// The word of the level it picked, in the speed column.
    level: &'a str,
    pub(crate) in_use: InUse<'a>,
}

impl Query<'_> {
    /// Whether it is an `/effort` line's.
    pub(crate) fn effort_command(&self) -> bool {
        self.command == Command::Effort
    }

    /// The text filtered by, without the blanks round it.
    fn typed(&self) -> &str {
        self.query.trim_matches(BLANKS)
    }

    /// The level the text picked, in the speed column.
    pub(crate) fn picked_level(&self) -> Effort {
        Effort::parse(self.level).unwrap_or_default()
    }

    /// The row of the model whose levels or speeds the column lists.
    pub(crate) fn entry<'c>(&self, catalog: Known<'c>) -> Option<&'c CatalogEntry> {
        match self.command {
            Command::Effort => catalog.row_for(self.in_use.model),
            Command::Model => catalog.entry(self.model?),
        }
    }
}

/// What the band knows of the catalog, as far as the column cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Known<'a> {
    /// Asked for, or about to be: `loading models...`.
    Loading,
    /// The runtime could not read it: `unable to load models`.
    Failed,
    /// The rows the runtime sent, in the menu's order -- possibly none.
    Rows(&'a [CatalogEntry]),
}

impl<'a> Known<'a> {
    fn rows(self) -> &'a [CatalogEntry] {
        match self {
            Self::Rows(rows) => rows,
            Self::Loading | Self::Failed => &[],
        }
    }

    /// The catalog's row for `id`, spelled exactly.
    pub(crate) fn entry(self, id: &str) -> Option<&'a CatalogEntry> {
        self.rows().iter().find(|entry| entry.id == id)
    }

    /// The catalog's row for `model` as the session names it -- its id or
    /// one of its aliases -- which is how `/effort` finds the model in force
    /// (`Shell::catalog_row`).
    pub(crate) fn row_for(self, model: &str) -> Option<&'a CatalogEntry> {
        self.rows().iter().find(|entry| entry.matches(model))
    }
}

/// What a model chosen in the first column leads to (`beginModelPickerOptions`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Chosen {
    /// The model has levels to choose from: the composer becomes this, and the
    /// effort column is open under its last token.
    Efforts(String),
    /// The model has no levels and a speed to choose: the composer becomes
    /// this -- `/model <id> default ` -- and the speed column is open under its
    /// last token.
    Speeds(String),
    /// The model has neither: the change is made at once, with the session's
    /// effort and speed as they stand.
    Commit(String),
}

/// What the footer previews while a later column is open
/// (`app_render_runtime.zig:653-668`, `:712-714`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Preview {
    /// The pending model.
    pub(crate) model: String,
    /// The level the text spells or the mark is on.
    pub(crate) effort: Effort,
    /// The speed the text spells or the mark is on -- as asked for, before the
    /// model's row is asked whether it offers it.
    pub(crate) speed: Speed,
}

/// The column's memory between keystrokes.
#[derive(Debug, Clone, Default)]
pub(crate) struct Column {
    /// The model the arrows moved to, or Tab wrote, and the same for the
    /// level and the speed below. Held as the value: a catalog refresh or a
    /// filter moves its row, never the mark.
    model_highlight: Option<String>,
    model_window: usize,
    effort_highlight: Option<Effort>,
    effort_window: usize,
    speed_highlight: Option<Speed>,
    speed_window: usize,
    /// The text an Enter that passed over the effort column wrote, while the
    /// composer still begins with it: the session keeps its own level then
    /// (`UntouchedEffort`).
    passed_over: Option<String>,
    /// The text Escape put the column away over.
    hidden: Option<String>,
}

impl Column {
    /// The composer read as a column's query, whether or not the column was
    /// put away (`modelPickerQuery` and `modelPlace`).
    ///
    /// An `/effort ` line's query is everything after the prefix, the blanks
    /// included. A `/model ` line's is the first word that picks nothing: the
    /// model, unless it is a catalog id with a level or a speed to pick and a
    /// blank follows it; then the level, unless it names one of that model's,
    /// a blank follows it and there is a speed to pick; then the speed.
    pub(crate) fn query<'t>(
        text: &'t str,
        in_use: InUse<'t>,
        catalog: Known<'_>,
    ) -> Option<Query<'t>> {
        let lead = blanks(text);
        let trimmed = &text[lead..];
        let at = |stage, command, start: usize| Query {
            stage,
            command,
            query: &trimmed[start..],
            token_start: lead + start,
            model: None,
            level: "",
            in_use,
        };
        if starts_with_ignoring_case(trimmed, EFFORT_PREFIX) {
            return Some(at(Stage::Effort, Command::Effort, EFFORT_PREFIX.len()));
        }
        if !starts_with_ignoring_case(trimmed, PREFIX) {
            return None;
        }
        let models = at(Stage::Model, Command::Model, PREFIX.len());
        let Some((id, level_at)) = closed_word(trimmed, PREFIX.len()) else {
            return Some(models);
        };
        let Some(entry) = catalog.entry(id) else {
            return Some(models);
        };
        let has_speed = Speed::chosen_for(entry);
        if !has_speed && Effort::options(entry).is_empty() {
            return Some(models);
        }
        let levels = Query {
            model: Some(id),
            ..at(Stage::Effort, Command::Model, level_at)
        };
        if !has_speed {
            return Some(levels);
        }
        match closed_word(trimmed, level_at) {
            Some((level, speed_at)) if level_named(entry, level).is_some() => Some(Query {
                model: Some(id),
                level,
                ..at(Stage::Speed, Command::Model, speed_at)
            }),
            _ => Some(levels),
        }
    }

    /// [`Self::query`], unless Escape put the column away over this text.
    pub(crate) fn active<'t>(
        &self,
        text: &'t str,
        in_use: InUse<'t>,
        catalog: Known<'_>,
    ) -> Option<Query<'t>> {
        if self.hidden.as_deref() == Some(text) {
            return None;
        }
        Self::query(text, in_use, catalog)
    }

    /// Escape over `text`: the column goes until the text changes, and the
    /// text stays (`hideListUntilEdit`).
    pub(crate) fn dismiss(&mut self, text: &str) {
        self.hidden = Some(text.to_string());
    }

    /// Whether there is nothing here an edit could change: nothing marked,
    /// nothing put away.
    pub(crate) fn at_rest(&self) -> bool {
        self.model_highlight.is_none()
            && self.effort_highlight.is_none()
            && self.speed_highlight.is_none()
            && self.passed_over.is_none()
            && self.hidden.is_none()
    }

    /// Takes a change to the composer, which now holds `text`
    /// (`reconcileInlinePickerAfterEdit`). The marks are the command line's,
    /// so a text that is no longer one lets them go.
    pub(crate) fn settle(&mut self, text: &str) {
        if self.hidden.as_deref().is_some_and(|hidden| hidden != text) {
            self.hidden = None;
        }
        if !shaped_line(text) {
            self.reset();
        }
        if self
            .passed_over
            .as_deref()
            .is_some_and(|written| !text.starts_with(written))
        {
            self.passed_over = None;
        }
    }

    /// Every column back on what is in use (`clearModelPickerFlow`).
    pub(crate) fn reset(&mut self) {
        *self = Self {
            hidden: self.hidden.take(),
            ..Self::default()
        };
    }

    /// The models `query` lists, ranked as the menu ranks them -- better
    /// matches first, equal ones in the catalog's order -- and the first
    /// [`MOST_MODELS`] of them (`modelCompletions`,
    /// `model_cache_runtime.zig:895-913@481104fd`; [`model_search`]).
    pub(crate) fn models<'c>(query: &str, catalog: Known<'c>) -> Vec<&'c CatalogEntry> {
        let mut models = model_search::ranked(catalog.rows(), |entry| entry.id.as_str(), query);
        models.truncate(MOST_MODELS);
        models
    }

    /// The model `query` names exactly, ignoring case and the blanks round it
    /// (`exactModelCompletion`, `:1149-1160`).
    pub(crate) fn exact_model<'c>(query: &str, catalog: Known<'c>) -> Option<&'c CatalogEntry> {
        let query = query.trim_matches(BLANKS);
        if query.is_empty() {
            return None;
        }
        Self::models(query, catalog)
            .into_iter()
            .find(|entry| entry.id.eq_ignore_ascii_case(query))
    }

    /// Every level the effort column lists before a filter: the `default`
    /// first, and nothing on an `/effort` line for a model with no levels. A
    /// `/model` line's lists the `default` for one, the level it runs at, so
    /// erasing back into that word shows its row (`effortColumnLevels`).
    pub(crate) fn levels(query: &Query<'_>, catalog: Known<'_>) -> Vec<Effort> {
        let Some(entry) = query.entry(catalog) else {
            return Vec::new();
        };
        match query.command {
            Command::Effort => effort_menu::offered(entry),
            Command::Model => {
                let levels = Effort::options(entry);
                if levels.is_empty() {
                    vec![Effort::Auto]
                } else {
                    levels
                }
            }
        }
    }

    /// The levels the column offers that `query` matches -- the default
    /// included, matched by the word it is shown as.
    pub(crate) fn efforts(query: &Query<'_>, catalog: Known<'_>) -> Vec<Effort> {
        let typed = query.typed();
        Self::levels(query, catalog)
            .into_iter()
            .filter(|effort| typed.is_empty() || contains_ignoring_case(effort.display(), typed))
            .collect()
    }

    /// The level `query` spells, when the column offers it
    /// (`exactEffortCompletionFrom`) -- spelled as the row spells it, or as
    /// the default in any case.
    pub(crate) fn exact_effort(query: &Query<'_>, catalog: Known<'_>) -> Option<Effort> {
        let entry = query.entry(catalog)?;
        let effort = level_named(entry, query.typed())?;
        match query.command {
            // `/effort` lists no row for a model without levels.
            Command::Effort => effort_menu::offered(entry).contains(&effort),
            Command::Model => true,
        }
        .then_some(effort)
    }

    /// Whether the band shows a column for `query`: always for a `/model`
    /// line, and for an `/effort` line only when the model in force has
    /// levels -- one without has no column, and Enter runs the command,
    /// which says why.
    pub(crate) fn shows(query: &Query<'_>, catalog: Known<'_>) -> bool {
        !query.effort_command() || !Self::levels(query, catalog).is_empty()
    }

    /// Visible models and the one mark shared by drawing, arrows, Tab and
    /// Enter (input_completion_runtime.zig:1379–1425, fx v0.0.20).
    fn model_rows<'c>(
        &self,
        query: &Query<'_>,
        catalog: Known<'c>,
    ) -> (Vec<&'c CatalogEntry>, usize) {
        let current = query.in_use.model;
        let typed = query.typed();
        let mut rows = Self::models(query.query, catalog);
        if typed.is_empty() && !rows.iter().any(|entry| entry.id == current) {
            if let Some(active) = catalog.entry(current) {
                rows.truncate(MOST_MODELS - 1);
                rows.push(active);
            }
        }
        let index = self
            .model_highlight
            .as_deref()
            .and_then(|id| rows.iter().position(|entry| entry.id == id))
            .or_else(|| {
                rows.iter().position(|entry| {
                    if typed.is_empty() {
                        entry.id == current
                    } else {
                        entry.id.eq_ignore_ascii_case(typed)
                    }
                })
            })
            .unwrap_or(0);
        (rows, index)
    }

    pub(crate) fn chosen_model<'c>(
        &self,
        query: &Query<'_>,
        catalog: Known<'c>,
    ) -> Option<&'c CatalogEntry> {
        let (rows, at) = self.model_rows(query, catalog);
        rows.get(at).copied()
    }

    /// The levels the filter keeps and the one marked: where the arrows went,
    /// else the one the text spells, else the one in use while nothing is
    /// typed, else the first (`effortColumnFrom`, `highlightRow`).
    fn effort_rows(&self, query: &Query<'_>, catalog: Known<'_>) -> (Vec<Effort>, usize) {
        let rows = Self::efforts(query, catalog);
        let at = |level: &Effort| rows.iter().position(|row| row == level);
        let index = self
            .effort_highlight
            .as_ref()
            .and_then(at)
            .or_else(|| Self::exact_effort(query, catalog).as_ref().and_then(at))
            .or_else(|| {
                query
                    .typed()
                    .is_empty()
                    .then(|| at(query.in_use.effort))
                    .flatten()
            })
            .unwrap_or(0);
        (rows, index)
    }

    /// The level Enter takes and the footer shows: the marked one -- which is
    /// how an `/effort HIGH` is `high`: no level is spelled `HIGH`, and of the
    /// two rows the filter keeps, ignoring case, the first is marked.
    pub(crate) fn chosen_effort(&self, query: &Query<'_>, catalog: Known<'_>) -> Option<Effort> {
        let (rows, index) = self.effort_rows(query, catalog);
        rows.into_iter().nth(index)
    }

    /// The speeds the picked model offers that `query` matches, in the
    /// column's order (`speedPickerLabelsFrom`).
    pub(crate) fn speeds(query: &Query<'_>, catalog: Known<'_>) -> Vec<Speed> {
        let typed = query.typed();
        query
            .entry(catalog)
            .map(Speed::options)
            .unwrap_or_default()
            .into_iter()
            .filter(|speed| typed.is_empty() || contains_ignoring_case(speed.label(), typed))
            .collect()
    }

    /// Where the mark is among `listed`: where the arrows went, else on the
    /// one spelled out, else on the one in use while nothing is typed, else on
    /// the first (`speedColumn`).
    fn speed_row(&self, query: &Query<'_>, listed: &[Speed]) -> usize {
        let typed = query.typed();
        let at = |speed: Speed| listed.iter().position(|row| *row == speed);
        self.speed_highlight
            .and_then(at)
            .or_else(|| Speed::parse(typed).and_then(at))
            .or_else(|| typed.is_empty().then(|| at(query.in_use.speed)).flatten())
            .unwrap_or(0)
    }

    /// The speed Enter takes: the marked one, and none with nothing listed
    /// (`selectedSpeedCompletion`).
    pub(crate) fn chosen_speed(&self, query: &Query<'_>, catalog: Known<'_>) -> Option<Speed> {
        let listed = Self::speeds(query, catalog);
        listed.get(self.speed_row(query, &listed)).copied()
    }

    /// Whether an Enter in the effort column would pass over it: nobody moved
    /// to a level or typed one, so the session keeps its own, which a model
    /// that lists it runs at again (`untouchedEffortPick`).
    pub(crate) fn passes_over(&self, query: &Query<'_>) -> bool {
        self.effort_highlight.is_none() && query.typed().is_empty()
    }

    /// The level the speed column's line changes to: the one the text picked,
    /// or `None` for one passed over.
    pub(crate) fn speed_effort(&self, query: &Query<'_>) -> Option<Effort> {
        self.passed_over.is_none().then(|| query.picked_level())
    }

    /// Opens what comes after `entry` (`openModelOptionColumn`): its levels;
    /// or, for a model with none, its speeds; or -- for a model with neither
    /// -- nothing, and the change is made. Each starts on what is in use.
    pub(crate) fn choose(&mut self, entry: &CatalogEntry) -> Chosen {
        self.reset();
        if !Effort::options(entry).is_empty() {
            Chosen::Efforts(format!("{PREFIX}{} ", entry.id))
        } else if Speed::chosen_for(entry) {
            Chosen::Speeds(speed_line(&entry.id, &Effort::Auto, ""))
        } else {
            Chosen::Commit(entry.id.clone())
        }
    }

    /// The speed column after `effort`, for a model that offers a speed: the
    /// text the composer becomes, and `None` for one that offers none
    /// (`submitModelPicker`, `advanceModelPickerOnSpace`).
    pub(crate) fn speeds_after(
        &mut self,
        entry: &CatalogEntry,
        effort: &Effort,
        passed_over: bool,
    ) -> Option<String> {
        if !Speed::chosen_for(entry) {
            return None;
        }
        self.reset();
        let text = speed_line(&entry.id, effort, "");
        self.passed_over = passed_over.then(|| text.clone());
        Some(text)
    }

    /// Left: back one column (`stepBackModelPicker`), and the text the
    /// composer goes back to. From the speeds, the levels of a model that has
    /// them, with the level the text picked marked -- unless it was passed
    /// over, and is the one in use; from the levels, or the speeds of a model
    /// with none, the model spelled out, with the mark on it. `None` from the
    /// model column, where Left moves the caret.
    pub(crate) fn step_back(&mut self, query: &Query<'_>, catalog: Known<'_>) -> Option<String> {
        let entry = catalog.entry(query.model?)?;
        let level = self.speed_effort(query);
        self.reset();
        if query.stage == Stage::Speed && !Effort::options(entry).is_empty() {
            self.effort_highlight = level;
            return Some(format!("{PREFIX}{} ", entry.id));
        }
        let models = Self::models(&entry.id, catalog);
        let index = models
            .iter()
            .position(|listed| listed.id == entry.id)
            .unwrap_or(0);
        self.model_highlight = Some(entry.id.clone());
        self.model_window = edge_start(0, models.len(), index, MOST_ROWS);
        Some(format!("{PREFIX}{}", entry.id))
    }

    /// Tab: the marked row written into the composer
    /// (`autocompleteModelPickerSelection`), which stays marked whatever rows
    /// the written word filters to: the model's id, with the column still on
    /// the models; the level after the model, or after `/effort `; or the
    /// speed after the level.
    pub(crate) fn complete(&mut self, query: &Query<'_>, catalog: Known<'_>) -> Option<String> {
        match query.stage {
            Stage::Model => {
                let id = self.chosen_model(query, catalog)?.id.clone();
                self.reset();
                let text = format!("{PREFIX}{id}");
                self.model_highlight = Some(id);
                Some(text)
            }
            Stage::Effort => {
                let effort = self.chosen_effort(query, catalog)?;
                self.reset();
                let text = match query.model {
                    None => format!("{EFFORT_PREFIX}{}", effort.display()),
                    Some(model) => format!("{PREFIX}{model} {}", effort.display()),
                };
                self.effort_highlight = Some(effort);
                Some(text)
            }
            Stage::Speed => {
                let speed = self.chosen_speed(query, catalog)?;
                self.speed_highlight = Some(speed);
                self.speed_window = 0;
                Some(speed_line(
                    query.model?,
                    &query.picked_level(),
                    speed.label(),
                ))
            }
        }
    }

    /// A move of `delta` rows in the open column, wrapping at both ends, and
    /// whether there was a row to move to (`navigateModelPicker`). The mark is
    /// kept as the value the new row names.
    pub(crate) fn step_by(&mut self, query: &Query<'_>, catalog: Known<'_>, delta: i64) -> bool {
        match query.stage {
            Stage::Model => {
                let (models, mut index) = self.model_rows(query, catalog);
                if models.is_empty() {
                    return false;
                }
                advance(&mut index, &mut self.model_window, models.len(), delta);
                self.model_highlight = Some(models[index].id.clone());
            }
            Stage::Effort => {
                let (rows, mut index) = self.effort_rows(query, catalog);
                if rows.is_empty() {
                    return false;
                }
                advance(&mut index, &mut self.effort_window, rows.len(), delta);
                self.effort_highlight = rows.into_iter().nth(index);
            }
            Stage::Speed => {
                let listed = Self::speeds(query, catalog);
                if listed.is_empty() {
                    return false;
                }
                let mut row = self.speed_row(query, &listed);
                advance(&mut row, &mut self.speed_window, listed.len(), delta);
                self.speed_highlight = Some(listed[row]);
            }
        }
        true
    }

    /// What the footer previews while a later column is open
    /// (`pickerEffortPreview`, `pickerSpeedPreview`): the picked model; the
    /// level Enter would take, or the one picked; and the speed Enter would
    /// take in the speed column, else the one in use. Nothing for an
    /// `/effort` line, whose footer is the model in force's with the level
    /// [`Self::chosen_effort`].
    pub(crate) fn preview(&self, query: &Query<'_>, catalog: Known<'_>) -> Option<Preview> {
        let model = query.model?;
        let entry = catalog.entry(model)?;
        let (effort, speed) = match query.stage {
            Stage::Speed => (
                Some(query.picked_level()),
                self.chosen_speed(query, catalog),
            ),
            Stage::Effort | Stage::Model => (self.chosen_effort(query, catalog), None),
        };
        Some(Preview {
            model: model.to_string(),
            // Nothing matches: the level the model runs at as the session asks.
            effort: effort.unwrap_or_else(|| {
                Some(query.in_use.effort)
                    .filter(|effort| effort.supported_by(entry))
                    .cloned()
                    .unwrap_or_default()
            }),
            speed: speed.unwrap_or(query.in_use.speed),
        })
    }

    /// The column's rows, exactly `height` of them ([`painted`]): the open
    /// column's items from `anchor` cells in, the marked one in the bold hint
    /// grey and the rest dim (`composePickerOptionRowAnnotated`,
    /// `picker_presentation.zig:785-830`), or the one dim line that says why
    /// there are none (`composePickerStatusRow`, `:850-891`), and blank rows to
    /// the height.
    pub(crate) fn rows(
        &self,
        query: &Query<'_>,
        catalog: Known<'_>,
        anchor: u16,
        cols: u16,
        height: u16,
        palette: Palette,
    ) -> Vec<String> {
        let (labels, marked, window): (Vec<String>, usize, usize) = match query.stage {
            Stage::Model => {
                let (rows, index) = self.model_rows(query, catalog);
                (
                    rows.into_iter().map(|entry| entry.id.clone()).collect(),
                    index,
                    self.model_window,
                )
            }
            Stage::Effort => {
                let (rows, index) = self.effort_rows(query, catalog);
                (
                    rows.iter()
                        .map(|effort| effort.display().to_string())
                        .collect(),
                    index,
                    self.effort_window,
                )
            }
            Stage::Speed => {
                let listed = Self::speeds(query, catalog);
                (
                    listed
                        .iter()
                        .map(|speed| speed.label().to_string())
                        .collect(),
                    self.speed_row(query, &listed),
                    self.speed_window,
                )
            }
        };
        let empty = match (query.stage, catalog) {
            (Stage::Model, Known::Loading) => "loading models...",
            (Stage::Model, Known::Failed) => "unable to load models",
            (Stage::Model, Known::Rows(_)) => "no matching models",
            (Stage::Effort, _) => "no matching effort",
            (Stage::Speed, _) => "no matching mode",
        };
        painted(
            &labels,
            (marked, window),
            empty,
            (anchor, cols),
            height,
            palette,
        )
    }
}

/// The rows of a column of `labels`, exactly `height` of them, from the cell
/// `anchor` on of a screen `cols` wide: the `marked` one bold and the rest dim,
/// scrolled from `window` to show it -- or, with nothing listed, `empty`.
pub(crate) fn painted(
    labels: &[String],
    (marked, window): (usize, usize),
    empty: &str,
    (anchor, cols): (u16, u16),
    height: u16,
    palette: Palette,
) -> Vec<String> {
    let indent = usize::from(anchor);
    let room = usize::from(cols).saturating_sub(indent);
    let row = |style: &str, text: &str| {
        let text = ellipsized(text, room);
        format!("{}{style}{text}{}", " ".repeat(indent), palette.reset())
    };
    let mut rows = Vec::with_capacity(usize::from(height));
    if room > 0 && labels.is_empty() {
        rows.push(row(palette.dim(), empty));
    } else if room > 0 {
        let marked = marked % labels.len();
        let start = edge_start(window, labels.len(), marked, height);
        let shown = labels.iter().enumerate().skip(start);
        rows.extend(shown.take(usize::from(height)).map(|(at, label)| {
            let style = if at == marked {
                palette.subtitle()
            } else {
                palette.dim()
            };
            row(style, label)
        }));
    }
    rows.resize(usize::from(height), String::new());
    rows
}

/// How many rows the band gives the column on a screen `terminal_rows` tall:
/// six, or what is left over the five the band always needs
/// (`activeListPickerReservedRows`, `picker_presentation.zig:634-639`).
pub(crate) fn height(terminal_rows: u16) -> u16 {
    terminal_rows.saturating_sub(5).clamp(1, MOST_ROWS)
}

/// Whether the composer's `text` is a `/model` or an `/effort` line with an
/// argument position, whatever blanks lead it -- the column's, open or put
/// away, and so never an `@` word or a slash word as well
/// (`inlinePickerTriggerKind`, `picker_state.zig:287-296@481104fd`). A prefix
/// check, whatever the length of `text`.
pub(crate) fn shaped_line(text: &str) -> bool {
    shaped(text.trim_start_matches(BLANKS))
}

/// Whether `trimmed` -- the composer without its leading blanks -- is a
/// `/model` or an `/effort` line with an argument position.
fn shaped(trimmed: &str) -> bool {
    starts_with_ignoring_case(trimmed, PREFIX) || starts_with_ignoring_case(trimmed, EFFORT_PREFIX)
}

/// Whether the composer's `text` is a bare `/effort`, any case, after any
/// leading blanks and with nothing after it (`isBareEffortCommandAtCursor`,
/// `picker_state.zig:540-544@481104fd`, the caret's half asked by the
/// caller): what Tab opens the `/effort ` column from on the level in use.
pub(crate) fn bare_effort(text: &str) -> bool {
    text.trim_start_matches(BLANKS)
        .eq_ignore_ascii_case(EFFORT_PREFIX.trim_end())
}

/// Whether `text` begins with `prefix`, ASCII case ignored.
fn starts_with_ignoring_case(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

/// What divides the words of a line.
const BLANKS: [char; 2] = [' ', '\t'];

/// The word of `text` at `start`, after the blanks there, and where the next
/// one begins -- or `None` while no blank follows it: only then has the person
/// moved on from it (`leadingWords`).
fn closed_word(text: &str, start: usize) -> Option<(&str, usize)> {
    let start = start + blanks(&text[start..]);
    let end = start + text[start..].find(BLANKS)?;
    Some((&text[start..end], end + blanks(&text[end..])))
}

/// The level of `entry` that `word` names; a model with no levels has the
/// default alone (`modelLevelNamed`).
fn level_named(entry: &CatalogEntry, word: &str) -> Option<Effort> {
    Effort::parse(word).filter(|level| level.is_default() || level.supported_by(entry))
}

/// `/model <model> <level> <speed>`, as far as it goes.
fn speed_line(model: &str, level: &Effort, speed: &str) -> String {
    format!("{PREFIX}{model} {} {speed}", level.display())
}

/// How many blanks `text` begins with, in bytes.
fn blanks(text: &str) -> usize {
    text.len() - text.trim_start_matches(BLANKS).len()
}

/// A move of `delta` rows of a mark over `count` rows -- past either end to
/// the other end -- and the window kept over it (`advanceSelection`,
/// `list_window.zig:40-53@481104fd`).
fn advance(index: &mut usize, window: &mut usize, count: usize, delta: i64) {
    *index = advanced(*index, count, delta);
    *window = edge_start(*window, count, *index, MOST_ROWS);
}

/// Whether the composer's `text` is an `/effort` line with an argument
/// position, whatever blanks lead it: one whose column lists the levels of
/// the model in force. A prefix check, whatever the length of `text`.
pub(crate) fn effort_line(text: &str) -> bool {
    starts_with_ignoring_case(text.trim_start_matches(BLANKS), EFFORT_PREFIX)
}

/// Whether `needle` occurs in `haystack`, ASCII case ignored
/// (`text_utils.containsIgnoreCase`).
fn contains_ignoring_case(haystack: &str, needle: &str) -> bool {
    haystack
        .to_ascii_lowercase()
        .contains(&needle.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::model::ModelFacts;
    use crate::tui::theme::Mode;

    const PALETTE: Palette = Palette { mode: Mode::Dark };

    fn entry(id: &str, efforts: &[&str]) -> CatalogEntry {
        CatalogEntry {
            id: id.to_string(),
            aliases: Vec::new(),
            name: None,
            efforts: efforts.iter().map(|effort| effort.to_string()).collect(),
            max_context: None,
            facts: ModelFacts::default(),
        }
    }

    /// `entry`, offering Fast and Ultra as told.
    fn sped(id: &str, efforts: &[&str], fast: bool, ultrafast: bool) -> CatalogEntry {
        let mut entry = entry(id, efforts);
        entry.facts.fast = fast;
        entry.facts.ultrafast = ultrafast;
        entry
    }

    /// The research harness's catalog, in the menu's order
    /// (`scripts/fxcap/scenarios/models.json`, `fx-model-40x120-space`):
    /// astra offers Fast (its `priority` tier) and Ultra, opus Fast (its
    /// `fast_options` toggle), and the other two neither.
    fn catalog() -> Vec<CatalogEntry> {
        vec![
            sped(
                "openai/gpt-6-astra",
                &["low", "medium", "high", "xhigh"],
                true,
                true,
            ),
            sped(
                "anthropic/claude-opus-5",
                &["low", "medium", "high", "max"],
                true,
                false,
            ),
            entry("fake/model-a", &[]),
            entry("xai/grok-4.7", &[]),
        ]
    }

    /// The column shapes the research catalog has no row for: levels and Ultra
    /// alone, Ultra alone, Fast alone, and levels with no speed.
    fn shapes() -> Vec<CatalogEntry> {
        vec![
            sped("openai/ultra-leveled", &["low", "high"], false, true),
            sped("openai/ultra-only", &[], false, true),
            sped("acme/fast-only", &[], true, false),
            entry("zai/glm-5.2", &["low", "high"]),
        ]
    }

    /// `text` as the column reads it, with `model` in force at its default
    /// level and the normal speed.
    fn read_on<'t>(text: &'t str, model: &'t str, catalog: Known<'_>) -> Query<'t> {
        read_at(text, (model, &Effort::Auto, Speed::Normal), catalog)
    }

    fn read_at<'t>(
        text: &'t str,
        (model, effort, speed): (&'t str, &'t Effort, Speed),
        catalog: Known<'_>,
    ) -> Query<'t> {
        let in_use = InUse {
            model,
            effort,
            speed,
        };
        Column::query(text, in_use, catalog).expect("a query")
    }

    /// Whether `text` is a column's line at all.
    fn reads(text: &str) -> bool {
        let in_use = InUse {
            model: "",
            effort: &Effort::Auto,
            speed: Speed::Normal,
        };
        Column::query(text, in_use, Known::Rows(&[])).is_some()
    }

    /// The rows without their colours.
    fn plain(rows: &[String]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let mut out = String::new();
                let mut chars = row.chars();
                while let Some(character) = chars.next() {
                    if character == '\u{1b}' {
                        for next in chars.by_ref() {
                            if next.is_ascii_alphabetic() {
                                break;
                            }
                        }
                        continue;
                    }
                    out.push(character);
                }
                out.trim_end().to_string()
            })
            .collect()
    }

    #[test]
    fn m23_empty_model_column_marks_current_even_past_the_first_32() {
        let catalog: Vec<_> = (0..36)
            .map(|i| entry(&format!("provider/model-{i:02}"), &[]))
            .collect();
        let known = Known::Rows(&catalog);
        let mut column = Column::default();
        let query = read_on("/model ", "provider/model-35", known);
        assert_eq!(column.chosen_model(&query, known), Some(&catalog[35]));
        let visible = column.rows(&query, known, 7, 120, 6, PALETTE);
        assert!(
            visible[5].contains(PALETTE.subtitle()) && visible[5].contains("provider/model-35")
        );
        assert!(column.step_by(&query, known, 1));
        assert_eq!(column.chosen_model(&query, known), Some(&catalog[0]));
        assert_eq!(
            column.complete(&query, known),
            Some("/model provider/model-00".into())
        );
    }

    #[test]
    fn m23_model_highlight_stays_with_the_selected_id_across_refresh() {
        let mut catalog = vec![entry("x/a", &[]), entry("x/b", &[]), entry("x/c", &[])];
        let mut column = Column::default();
        let query = read_on("/model ", "x/b", Known::Rows(&[]));
        assert_eq!(
            column.chosen_model(&query, Known::Rows(&catalog)),
            Some(&catalog[1])
        );
        assert!(column.step_by(&query, Known::Rows(&catalog), 1));
        catalog.reverse();
        assert_eq!(
            column
                .chosen_model(&query, Known::Rows(&catalog))
                .unwrap()
                .id,
            "x/c"
        );
        let drawn = column.rows(&query, Known::Rows(&catalog), 7, 120, 3, PALETTE);
        assert!(drawn[0].contains(PALETTE.subtitle()) && drawn[0].contains("x/c"));
        catalog.remove(0);
        assert_eq!(
            column
                .chosen_model(&query, Known::Rows(&catalog))
                .unwrap()
                .id,
            "x/b"
        );
    }

    #[test]
    fn m23_arrows_override_exact_matches_and_tab_uses_the_painted_value() {
        let catalog = vec![entry("x/a", &[]), entry("x/abc", &[])];
        let known = Known::Rows(&catalog);
        let mut column = Column::default();
        let query = read_on("/model x/a", "x/abc", known);
        assert_eq!(column.chosen_model(&query, known), Some(&catalog[0]));
        assert!(column.step_by(&query, known, 1));
        assert_eq!(column.chosen_model(&query, known), Some(&catalog[1]));
        assert_eq!(column.complete(&query, known), Some("/model x/abc".into()));
    }

    #[test]
    fn the_column_is_the_one_the_text_names() {
        // `modelPlace` v0.0.21: a word is picked when it names an option of
        // its column and a blank follows it, however it got there.
        let rows: Vec<_> = catalog().into_iter().chain(shapes()).collect();
        let known = Known::Rows(&rows);
        for text in ["/model", "/models x", "say /model x"] {
            assert!(!reads(text), "{text}");
        }
        let place = |text: &str| {
            let query = read_on(text, "", known);
            (query.stage, query.query.to_string(), query.token_start)
        };
        for (text, stage, query, at) in [
            ("/model ", Stage::Model, "", 7),
            ("  /MODEL gpt", Stage::Model, "gpt", 9),
            (
                "/model openai/gpt-6-astra",
                Stage::Model,
                "openai/gpt-6-astra",
                7,
            ),
            ("/model openai/gpt-6-astra ", Stage::Effort, "", 26),
            ("/model openai/gpt-6-astra hi", Stage::Effort, "hi", 26),
            ("/model openai/gpt-6-astra high", Stage::Effort, "high", 26),
            ("/model openai/gpt-6-astra max ", Stage::Effort, "max ", 26),
            ("/model openai/gpt-6-astra high ", Stage::Speed, "", 31),
            (
                "/model openai/gpt-6-astra  low \t fa",
                Stage::Speed,
                "fa",
                33,
            ),
            // Levels and no speed: the last column is the levels'.
            ("/model zai/glm-5.2 low ", Stage::Effort, "low ", 19),
            // A speed and no levels: the default is its one level.
            ("/model openai/ultra-only def", Stage::Effort, "def", 25),
            ("/model openai/ultra-only default ", Stage::Speed, "", 33),
            // Nothing more to pick, or no such id: the models'.
            (
                "/model fake/model-a high",
                Stage::Model,
                "fake/model-a high",
                7,
            ),
            ("/model gpt high", Stage::Model, "gpt high", 7),
        ] {
            assert_eq!(place(text), (stage, query.to_string(), at), "{text:?}");
        }
        // With no catalog in hand no word names anything.
        assert_eq!(
            read_on("/model openai/gpt-6-astra high ", "", Known::Loading).stage,
            Stage::Model
        );
    }

    #[test]
    fn a_model_leads_to_its_levels_or_its_speeds_or_to_the_change() {
        let rows = catalog();
        let shaped = shapes();
        let mut column = Column::default();
        assert_eq!(
            column.choose(&rows[0]),
            Chosen::Efforts("/model openai/gpt-6-astra ".to_string())
        );
        assert_eq!(
            column.choose(&shaped[1]),
            Chosen::Speeds("/model openai/ultra-only default ".to_string())
        );
        assert_eq!(
            column.choose(&rows[2]),
            Chosen::Commit("fake/model-a".to_string())
        );
        // And a level to the speeds of a model that offers either, or to the
        // change.
        let high = named("high");
        for (entry, text) in [
            (&rows[0], Some("/model openai/gpt-6-astra high ")),
            (&rows[1], Some("/model anthropic/claude-opus-5 high ")),
            (&shaped[0], Some("/model openai/ultra-leveled high ")),
            (&shaped[3], None),
        ] {
            assert_eq!(column.speeds_after(entry, &high, false).as_deref(), text);
        }
    }

    #[test]
    fn each_column_starts_on_what_is_in_use() {
        // `highlightRow` v0.0.21: an Enter that changes nothing keeps it.
        let rows = catalog();
        let known = Known::Rows(&rows);
        let (high, low, max) = (named("high"), named("low"), named("max"));
        let levels = "/model openai/gpt-6-astra ";
        let speeds = "/model openai/gpt-6-astra low ";
        let mut column = Column::default();
        let query = read_at(levels, ("", &high, Speed::Fast), known);
        assert_eq!(
            shown(&Column::efforts(&query, known)),
            ["default", "low", "medium", "high", "xhigh"]
        );
        assert_eq!(column.chosen_effort(&query, known), Some(high.clone()));
        let query = read_at(speeds, ("", &high, Speed::Fast), known);
        assert_eq!(
            Column::speeds(&query, known),
            [Speed::Normal, Speed::Fast, Speed::Ultrafast]
        );
        assert_eq!(column.chosen_speed(&query, known), Some(Speed::Fast));
        // A level or a speed the model does not list: the first row.
        let query = read_at(levels, ("", &max, Speed::Normal), known);
        assert_eq!(column.chosen_effort(&query, known), Some(Effort::Auto));
        let query = read_at(
            "/model anthropic/claude-opus-5 low ",
            ("", &low, Speed::Ultrafast),
            known,
        );
        assert_eq!(column.chosen_speed(&query, known), Some(Speed::Normal));
        // Once something is typed, the one spelled out, else the best match.
        let at = |text: &'static str| read_at(text, ("", &high, Speed::Normal), known);
        for (text, level) in [
            ("/model openai/gpt-6-astra low", Some(low.clone())),
            ("/model openai/gpt-6-astra h", Some(high.clone())),
            ("/model openai/gpt-6-astra max", None),
        ] {
            assert_eq!(column.chosen_effort(&at(text), known), level, "{text}");
        }
        for (text, speed) in [
            ("/model openai/gpt-6-astra low fast", Some(Speed::Fast)),
            (
                "/model openai/gpt-6-astra low ULTRAFAST",
                Some(Speed::Ultrafast),
            ),
            ("/model openai/gpt-6-astra low fa", Some(Speed::Fast)),
            ("/model openai/gpt-6-astra low slow", None),
            ("/model anthropic/claude-opus-5 low ultrafast", None),
        ] {
            assert_eq!(column.chosen_speed(&at(text), known), speed, "{text}");
        }
        let none = at("/model openai/gpt-6-astra low slow");
        assert_eq!(
            plain(&column.rows(&none, known, 30, 120, 6, PALETTE))[0],
            format!("{}no matching mode", " ".repeat(30))
        );
        // Moved to, a value stays marked while a row shows it.
        assert!(column.step_by(&at(levels), known, 1));
        assert_eq!(
            column.chosen_effort(&at(levels), known),
            Some(named("xhigh"))
        );
        assert_eq!(
            column.chosen_effort(&at("/model openai/gpt-6-astra high"), known),
            Some(named("xhigh"))
        );
        assert_eq!(
            column.chosen_effort(&at("/model openai/gpt-6-astra low"), known),
            Some(low)
        );
        for speed in [Speed::Fast, Speed::Ultrafast, Speed::Normal] {
            assert!(column.step_by(&at(speeds), known, 1));
            assert_eq!(column.chosen_speed(&at(speeds), known), Some(speed));
        }
    }

    #[test]
    fn a_level_passed_over_stays_the_sessions() {
        // `untouchedEffortPick` v0.0.21.
        let rows = catalog();
        let known = Known::Rows(&rows);
        let max = named("max");
        let at = |text| read_at(text, ("", &max, Speed::Normal), known);
        let (levels, speeds) = (
            "/model openai/gpt-6-astra ",
            "/model openai/gpt-6-astra default ",
        );
        let mut column = Column::default();
        assert!(column.passes_over(&at(levels)));
        let text = column.speeds_after(&rows[0], &Effort::Auto, true);
        assert_eq!(text.as_deref(), Some(speeds));
        column.settle(speeds);
        assert_eq!(column.speed_effort(&at(speeds)), None);
        // Typing the speed keeps it so, and so does going back.
        let typed = "/model openai/gpt-6-astra default fast";
        column.settle(typed);
        assert_eq!(column.speed_effort(&at(typed)), None);
        assert_eq!(column.step_back(&at(typed), known).as_deref(), Some(levels));
        assert!(column.passes_over(&at(levels)));
        // Another level in its place is the person's own; so is one moved to.
        column.speeds_after(&rows[0], &Effort::Auto, true);
        let changed = "/model openai/gpt-6-astra high ";
        column.settle(changed);
        assert_eq!(column.speed_effort(&at(changed)), Some(named("high")));
        assert_eq!(
            column.step_back(&at(changed), known).as_deref(),
            Some(levels)
        );
        assert!(!column.passes_over(&at(levels)));
        assert_eq!(
            column.chosen_effort(&at(levels), known),
            Some(named("high"))
        );
        assert!(!column.passes_over(&at("/model openai/gpt-6-astra low")));
    }

    #[test]
    fn left_steps_back_to_the_model_with_the_mark_on_it() {
        let rows: Vec<_> = catalog().into_iter().chain(shapes()).collect();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        let models = read_on("/model gpt", "", known);
        assert_eq!(column.step_back(&models, known), None, "the caret's");
        for (from, id) in [
            ("/model anthropic/claude-opus-5 ", "anthropic/claude-opus-5"),
            // The speeds of a model with no levels to go back to.
            ("/model openai/ultra-only default ", "openai/ultra-only"),
        ] {
            let text = column
                .step_back(&read_on(from, "", known), known)
                .expect("a step back");
            assert_eq!(text, format!("/model {id}"));
            column.settle(&text);
            let query = read_on(&text, "", known);
            assert_eq!(query.stage, Stage::Model);
            assert_eq!(
                column
                    .chosen_model(&query, known)
                    .map(|entry| entry.id.as_str()),
                Some(id)
            );
        }
    }

    #[test]
    fn escape_puts_the_column_away_until_the_text_changes() {
        // `hideListUntilEdit` v0.0.21.
        let in_use = InUse {
            model: "",
            effort: &Effort::Auto,
            speed: Speed::Normal,
        };
        let mut column = Column::default();
        column.dismiss("/model gpt");
        column.settle("/model gpt");
        assert_eq!(column.active("/model gpt", in_use, Known::Loading), None);
        assert!(!column.at_rest());
        column.settle("/model gp");
        assert!(column.at_rest());
        for text in ["/model gp", "/model gpt"] {
            assert!(column.active(text, in_use, Known::Loading).is_some());
        }
    }

    #[test]
    fn the_footer_previews_what_enter_would_take_and_no_speed_before_its_column() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let auto = Effort::Auto;
        let at = |text: &'static str| read_at(text, ("", &auto, Speed::Normal), known);
        let mut column = Column::default();
        assert_eq!(column.preview(&at("/model gpt"), known), None);
        let preview = |effort: Effort, speed: Speed| {
            Some(Preview {
                model: "openai/gpt-6-astra".to_string(),
                effort,
                speed,
            })
        };
        // The speed in use until one is chosen, though the model offers Fast:
        // `fx-model-column-40x120-gpt-enter` v0.0.21 has no `⚡︎`.
        let levels = "/model openai/gpt-6-astra ";
        assert_eq!(
            column.preview(&at(levels), known),
            preview(Effort::Auto, Speed::Normal)
        );
        assert!(column.step_by(&at(levels), known, 1));
        assert_eq!(
            column.preview(&at(levels), known),
            preview(named("low"), Speed::Normal)
        );
        assert_eq!(
            column.preview(&at("/model openai/gpt-6-astra zz"), known),
            preview(Effort::Auto, Speed::Normal)
        );
        let speeds = "/model openai/gpt-6-astra high ";
        assert_eq!(
            column.preview(&at(speeds), known),
            preview(named("high"), Speed::Normal)
        );
        assert!(column.step_by(&at(speeds), known, 1));
        assert_eq!(
            column.preview(&at(speeds), known),
            preview(named("high"), Speed::Fast)
        );
        // Spelled out and not offered: none (`explicit-bad`).
        let refused = at("/model anthropic/claude-opus-5 high ultrafast");
        assert_eq!(
            column.preview(&refused, known),
            Some(Preview {
                model: "anthropic/claude-opus-5".to_string(),
                effort: named("high"),
                speed: Speed::Normal,
            })
        );
    }

    #[test]
    fn tab_at_the_speeds_writes_all_three_tokens_and_keeps_the_column() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        let query = read_on("/model openai/gpt-6-astra medium ", "", known);
        assert!(column.step_by(&query, known, 2));
        let written = column.complete(&query, known).expect("a line");
        assert_eq!(written, "/model openai/gpt-6-astra medium ultrafast");
        let query = read_on(&written, "", known);
        assert_eq!(query.stage, Stage::Speed);
        assert_eq!(column.chosen_speed(&query, known), Some(Speed::Ultrafast));
    }

    #[test]
    fn typing_filters_the_models_by_id_ignoring_case() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let ids = |query: &str| {
            Column::models(query, known)
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids("").len(), 4);
        assert_eq!(ids("GPT"), ["openai/gpt-6-astra"]);
        assert!(ids("nothing").is_empty());
        assert_eq!(
            Column::exact_model(" FAKE/model-a ", known).map(|entry| entry.id.as_str()),
            Some("fake/model-a")
        );
        assert_eq!(Column::exact_model("fake", known), None);
    }

    #[test]
    fn tab_writes_the_marked_row_into_the_composer() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        let query = read_on("/model gr", "", known);
        assert_eq!(
            column.complete(&query, known),
            Some("/model xai/grok-4.7".to_string())
        );
        column.choose(&rows[0]);
        let query = read_on("/model openai/gpt-6-astra ", "", known);
        assert!(column.step_by(&query, known, 1));
        assert!(column.step_by(&query, known, 1));
        assert_eq!(
            column.complete(&query, known),
            Some("/model openai/gpt-6-astra medium".to_string())
        );
    }

    #[test]
    fn the_arrows_wrap_at_both_ends() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        let query = read_on("/model ", "", known);
        assert!(column.step_by(&query, known, -1));
        assert_eq!(
            column
                .chosen_model(&query, known)
                .map(|entry| entry.id.as_str()),
            Some("xai/grok-4.7")
        );
        assert!(column.step_by(&query, known, 1));
        assert_eq!(
            column
                .chosen_model(&query, known)
                .map(|entry| entry.id.as_str()),
            Some("openai/gpt-6-astra")
        );
        let none = read_on("/model zzz", "", known);
        assert!(!column.step_by(&none, known, 1), "nothing to move over");
    }

    #[test]
    fn the_rows_are_drawn_under_the_argument_six_high() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let column = Column::default();
        let query = read_on("/model ", "", known);
        let drawn = column.rows(&query, known, 9, 120, 6, PALETTE);
        assert_eq!(
            plain(&drawn),
            [
                "         openai/gpt-6-astra",
                "         anthropic/claude-opus-5",
                "         fake/model-a",
                "         xai/grok-4.7",
                "",
                ""
            ]
        );
        // What it says in place of rows (`picker_presentation.zig:883-891`).
        for (known, said) in [
            (Known::Loading, "loading models..."),
            (Known::Failed, "unable to load models"),
            (Known::Rows(&rows), "no matching models"),
        ] {
            let query = read_on("/model zzz", "", known);
            assert_eq!(
                plain(&column.rows(&query, known, 9, 120, 6, PALETTE))[0],
                format!("         {said}")
            );
        }
        let mut efforts = Column::default();
        efforts.choose(&rows[0]);
        let query = read_on("/model openai/gpt-6-astra zzz", "", known);
        assert_eq!(
            plain(&efforts.rows(&query, known, 28, 120, 6, PALETTE))[0],
            format!("{}no matching effort", " ".repeat(28))
        );
    }

    #[test]
    fn the_column_is_six_rows_or_what_the_screen_leaves() {
        assert_eq!(height(40), 6);
        assert_eq!(height(9), 4);
        assert_eq!(height(3), 1);
    }

    const ASTRA: &str = "openai/gpt-6-astra";

    fn named(level: &str) -> Effort {
        Effort::Named(level.to_string())
    }

    /// The levels a column lists, as they are shown.
    fn shown(levels: &[Effort]) -> Vec<&str> {
        levels.iter().map(Effort::display).collect()
    }

    #[test]
    fn an_effort_line_lists_the_levels_of_the_model_in_force() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let query = read_on("/effort ", ASTRA, known);
        assert_eq!(
            (query.stage, query.command, query.query, query.token_start),
            (Stage::Effort, Command::Effort, "", 8)
        );
        let query = read_on("  /EFFORT two words", ASTRA, known);
        assert_eq!((query.query, query.token_start), ("two words", 10));
        for text in ["/effort", "/efforts x", "say /effort x"] {
            assert!(!reads(text), "{text}");
        }
        assert!(shaped_line("  /Effort x"));
        assert!(effort_line(" \t/EFFORT "));
        assert!(!effort_line("/effort"));
        assert!(!effort_line("/model x"));
        assert!(bare_effort("/effort"));
        assert!(bare_effort(" \t/EFFORT"));
        assert!(!bare_effort("/effort "));
        assert!(!bare_effort("/efforts"));
        // Its footer is not a picked model's, and the model is found by an
        // alias as well as by its id, as the command finds it.
        let query = read_on("/effort ", ASTRA, known);
        assert_eq!(Column::default().preview(&query, known), None);
        let mut aliased = catalog();
        aliased[0].aliases = vec!["astra".to_string()];
        let aliased = Known::Rows(&aliased);
        let query = read_on("/effort ", "astra", aliased);
        assert_eq!(
            shown(&Column::efforts(&query, aliased)),
            ["default", "low", "medium", "high", "xhigh"]
        );
    }

    #[test]
    fn enter_on_an_effort_line_takes_the_row_the_footer_shows() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        let low = named("low");
        let at = |text| read_at(text, (ASTRA, &low, Speed::Normal), known);
        for (text, level) in [
            // `fx-p5-effort-fork-effort-column-40x120-space-first` v0.0.21:
            // the level in use.
            ("/effort ", Some(low.clone())),
            // No level is spelled `HIGH`; of `high` and `xhigh` the first is
            // marked.
            ("/effort HIGH", Some(named("high"))),
            ("/effort med", Some(named("medium"))),
            ("/effort Default", Some(Effort::Auto)),
            // Nothing to apply: Enter goes on to the command, which says why.
            ("/effort bogus", None),
            ("/effort max", None),
            ("/effort two words", None),
        ] {
            assert_eq!(column.chosen_effort(&at(text), known), level, "{text}");
        }
        // Moved to, it is taken whatever is spelled (`follows_arrows`).
        assert!(column.step_by(&at("/effort high"), known, 1));
        for text in ["/effort high", "/effort hi"] {
            assert_eq!(column.chosen_effort(&at(text), known), Some(named("xhigh")));
        }
    }

    #[test]
    fn tab_in_the_effort_column_writes_the_level_and_keeps_it_marked() {
        // `fx-p5-effort-fork-effort-column-40x120-col-fill`, from `medium`:
        // Down to `high`, Tab writes `/effort high`, which lists `high` and
        // `xhigh` with `high` marked.
        let rows = catalog();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        let medium = named("medium");
        let at = |text| read_at(text, (ASTRA, &medium, Speed::Normal), known);
        assert!(column.step_by(&at("/effort "), known, 1));
        assert_eq!(
            column.complete(&at("/effort "), known).as_deref(),
            Some("/effort high")
        );
        assert_eq!(
            column.chosen_effort(&at("/effort high"), known),
            Some(named("high"))
        );
        // The default is written as it is shown.
        assert_eq!(
            column.complete(&at("/effort def"), known).as_deref(),
            Some("/effort default")
        );
        assert_eq!(column.complete(&at("/effort zz"), known), None);
    }

    #[test]
    fn a_model_without_levels_has_no_effort_column() {
        let rows = catalog();
        let known = Known::Rows(&rows);
        let column = Column::default();
        let with = read_on("/effort ", ASTRA, known);
        assert!(Column::shows(&with, known));
        for (model, catalog) in [
            ("fake/model-a", known),
            ("acme/unlisted", known),
            (ASTRA, Known::Loading),
            (ASTRA, Known::Failed),
        ] {
            let query = read_on("/effort ", model, catalog);
            assert!(!Column::shows(&query, catalog), "{model}");
            assert_eq!(column.chosen_effort(&query, catalog), None, "{model}");
        }
        // A `/model` line always has one.
        let model = read_on("/model zzz", ASTRA, known);
        assert!(Column::shows(&model, Known::Loading));
    }

    #[test]
    fn the_effort_column_is_drawn_under_the_argument() {
        // `fx-p5-effort-fork-effort-column-40x120-col-space`, `-col-nomatch`.
        let rows = catalog();
        let known = Known::Rows(&rows);
        let column = Column::default();
        let query = read_on("/effort ", ASTRA, known);
        assert_eq!(
            plain(&column.rows(&query, known, 10, 120, 6, PALETTE)),
            [
                "          default",
                "          low",
                "          medium",
                "          high",
                "          xhigh",
                ""
            ]
        );
        assert_eq!(
            plain(&column.rows(
                &read_on("/effort zz", ASTRA, known),
                known,
                10,
                120,
                6,
                PALETTE
            ))[0],
            "          no matching effort"
        );
    }

    /// fx's completions case's catalog (`:2129-2134@481104fd`), and the model
    /// `cs45` is for.
    fn ranked() -> Vec<CatalogEntry> {
        [
            "openai/gpt-4.5-preview",
            "openai/gpt-5",
            "anthropic/claude-opus-4.8",
            "acme/gpt5-lite",
            "anthropic/claude-sonnet-4.5",
        ]
        .iter()
        .map(|id| entry(id, &[]))
        .collect()
    }

    fn typed(query: &str) -> Query<'_> {
        Query {
            stage: Stage::Model,
            command: Command::Model,
            query,
            token_start: PREFIX.len(),
            model: None,
            level: "",
            in_use: InUse {
                model: "",
                effort: &Effort::Auto,
                speed: Speed::Normal,
            },
        }
    }

    #[test]
    fn the_column_lists_its_models_ranked_as_fxs_completions_are() {
        // `model completions rank fuzzy matches below verbatim ones`
        // (`src/core/app/model_cache_runtime.zig:2125-2156@481104fd`).
        let rows = ranked();
        let known = Known::Rows(&rows);
        let ids = |query: &str| {
            Column::models(query, known)
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            ids("gpt5"),
            ["acme/gpt5-lite", "openai/gpt-5", "openai/gpt-4.5-preview"]
        );
        assert_eq!(ids("anthropic opus"), ["anthropic/claude-opus-4.8"]);
        assert_eq!(ids("cs45"), ["anthropic/claude-sonnet-4.5"]);
        assert_eq!(ids("").len(), 5);
        assert_eq!(ids("")[0], "openai/gpt-4.5-preview");
        // An exact id is a substring match, and a fuzzy one can rank under it
        // (`p5-input-model-rank` `c-gpt5-tab`).
        assert_eq!(
            ids("openai/gpt-5"),
            ["openai/gpt-5", "openai/gpt-4.5-preview"]
        );
        // The id alone: not a name or an alias the row carries.
        let mut glm = entry("zai/glm-5", &[]);
        glm.name = Some("Zhipu GLM".to_string());
        glm.aliases = vec!["zhipu".to_string()];
        let named = [glm];
        assert!(Column::models("zhipu", Known::Rows(&named)).is_empty());
        assert_eq!(Column::models("z.ai glm", Known::Rows(&named)).len(), 1);

        // fx fills its 32 places rank by rank (`modelCompletions`, `:897-913`),
        // so the cap keeps the best matches, not the first in the catalog.
        let mut many: Vec<CatalogEntry> = (0..MOST_MODELS)
            .map(|n| entry(&format!("acme/gpt-4.5-r{n}"), &[]))
            .collect();
        many.push(entry("acme/gpt5-last", &[]));
        let listed = Column::models("gpt5", Known::Rows(&many));
        assert_eq!(listed.len(), MOST_MODELS);
        assert_eq!(listed[0].id, "acme/gpt5-last");
        assert_eq!(listed[MOST_MODELS - 1].id, "acme/gpt-4.5-r30");
    }

    #[test]
    fn enter_and_the_arrows_take_the_ranked_rows() {
        let rows = ranked();
        let known = Known::Rows(&rows);
        let chosen = |column: &Column, query: &str| {
            column
                .chosen_model(&typed(query), known)
                .map(|entry| entry.id.clone())
        };
        // `/model cs45` and Enter: the first row the column lists.
        let mut column = Column::default();
        assert_eq!(
            chosen(&column, "cs45").as_deref(),
            Some("anthropic/claude-sonnet-4.5")
        );
        // Down from acme/gpt5-lite is openai/gpt-5, the second rank's.
        assert!(column.step_by(&typed("gpt5"), known, 1));
        assert_eq!(chosen(&column, "gpt5").as_deref(), Some("openai/gpt-5"));
        // An id spelled out in any case is that model.
        assert_eq!(
            Column::exact_model("OPENAI/gpt-5", known).map(|entry| entry.id.as_str()),
            Some("openai/gpt-5")
        );
    }

    #[test]
    fn tab_keeps_the_mark_on_the_model_it_wrote() {
        // Under the ranks the line Tab writes can list more than its own row
        // -- `openai/gpt-5` finds `openai/gpt-4.5-preview` fuzzily -- so the
        // mark stays with the model and not with the row Down put it on
        // (`p5-input-model-rank` `c-gpt5-tab`).
        let rows = ranked();
        let known = Known::Rows(&rows);
        let mut column = Column::default();
        assert!(column.step_by(&typed("gpt5"), known, 1));
        assert_eq!(
            column.complete(&typed("gpt5"), known),
            Some("/model openai/gpt-5".to_string())
        );
        let drawn = plain(&column.rows(&typed("openai/gpt-5"), known, 7, 120, 2, PALETTE));
        assert_eq!(
            drawn,
            ["       openai/gpt-5", "       openai/gpt-4.5-preview"]
        );
        let marked = column.rows(&typed("openai/gpt-5"), known, 7, 120, 2, PALETTE);
        assert!(
            marked[0].contains(PALETTE.subtitle()) && !marked[1].contains(PALETTE.subtitle()),
            "the mark is not on the first row: {marked:?}"
        );
    }
}
