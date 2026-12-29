use super::{Group, Item, Page, Row, Sheet, Value, lang};
use std::path::PathBuf;
use std::sync::Arc;

pub(super) const NAME: &str = "Graphics Benchmark";
pub(super) const ABOUT: &str = "Find which extra settings make the game faster on this computer. Results stay on this computer.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchmarkAction {
    /// Lists the settings to check before starting.
    Run,
    Start,
    /// Leaves that list.
    Back,
    Stop,
    /// Measures the other graphics APIs, each in a game of its own.
    TestApis,
    /// Switches a suggestion on, or back to what it was.
    Toggle(usize),
    /// Shows a suggestion's before and after pictures.
    Compare(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchmarkRow {
    Action(BenchmarkAction),
    Status,
    /// A line of the measurement.
    Summary(usize),
}

#[derive(Clone, Debug, Default)]
pub struct BenchmarkView {
    pub status: &'static str,
    /// Percent done of what `status` says is running.
    pub progress: Option<u32>,
    pub can_start: bool,
    pub can_test_apis: bool,
    pub summary: Option<BenchmarkSummary>,
    pub suggestions: Vec<BenchmarkSuggestion>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BenchmarkLimit {
    Cpu,
    Gpu,
    Even,
    Unknown,
}

/// The player's own settings as measured.
#[derive(Clone, Copy, Debug)]
pub struct BenchmarkSummary {
    pub average: u32,
    pub low: u32,
    pub stutters: u64,
    pub limit: BenchmarkLimit,
}

#[derive(Clone, Debug)]
pub struct BenchmarkSuggestion {
    /// The setting's key and the suggested value, as `options-set` takes them.
    pub key: String,
    pub value: String,
    /// Percent more frames a second, measured on its own.
    pub gain: u32,
    /// The setting has the suggested value now.
    pub on: bool,
    /// The scene without and with it.
    pub pictures: Option<[PathBuf; 2]>,
}

/// What switching a suggestion on does, in the player's words.
pub fn suggestion_name(suggestion: &BenchmarkSuggestion) -> String {
    change_name(&suggestion.key, &suggestion.value)
}

/// What changing `key` to `value` does, in the player's words.
pub fn change_name(key: &str, value: &str) -> String {
    let text = |name: &str| lang::get(name);
    let within = |name: &str| lang::tr(name, &[&value]);
    match key {
        "simpleDistantChunks" => within("Simple distant chunks past %s chunks"),
        "simpleDistantDecorations" => within("Simple distant decorations past %s blocks"),
        "simpleDistantMobs" => within("Simple distant mobs past %s blocks"),
        "opaqueIce" => text("Opaque ice"),
        "renderClouds" => text("Clouds off"),
        "particles" => text("Minimal particles"),
        "entityShadows" => text("Entity shadows off"),
        "mipmapLevels" => text("Mipmaps off"),
        "biomeBlendRadius" => text("Biome blend off"),
        "entityDistanceScaling" => text("Entity distance 50%"),
        "weatherRadius" => within("Weather radius %s"),
        "cutoutLeaves" => text("Solid leaves"),
        "graphicsApi" => within("Use %s (restart to apply)"),
        other => other.to_owned(),
    }
}

const GREEN: u32 = crate::menu_style::hud_colour(0x55ff55, 255);
const ORANGE: u32 = crate::menu_style::hud_colour(0xffaa00, 255);
const RED: u32 = crate::menu_style::hud_colour(0xff5555, 255);

/// Green where 60 FPS holds, orange where it plays but dips, red where it doesn't.
fn fps_colour(low: u32) -> u32 {
    if low >= 60 {
        GREEN
    } else if low >= 30 {
        ORANGE
    } else {
        RED
    }
}

fn button(action: BenchmarkAction, name: &str, agent_id: &'static str) -> Row<Item> {
    let mut row = Row::new(
        Item::Benchmark(BenchmarkRow::Action(action)),
        lang::get(name),
        Value::Press,
    );
    row.agent_id = Some(agent_id);
    row
}

/// The sheet; with `setup`, the player's settings as rows, to check before starting.
pub(super) fn sheet(view: &Arc<BenchmarkView>, setup: Option<Vec<Row<Item>>>) -> Sheet<Page, Item> {
    let item = |row| Item::Benchmark(row);
    let status = match view.progress {
        Some(percent) => lang::tr(
            "%s (%s%%)",
            &[&lang::get(view.status), &percent.to_string()],
        ),
        None => lang::get(view.status),
    };
    if let Some(rows) = setup {
        let start = button(
            BenchmarkAction::Start,
            "Start benchmark",
            "graphics-benchmark-start",
        )
        .about(lang::get(
            "Tests in this window for a few minutes. These settings are never changed.",
        ))
        .live(view.can_start);
        let back = button(BenchmarkAction::Back, "Back", "graphics-benchmark-back");
        return page(vec![
            Group {
                name: "Set these how you want to play",
                rows,
            },
            Group {
                name: "Then start",
                rows: vec![start, back],
            },
        ]);
    }
    let run = if view.can_start {
        button(
            BenchmarkAction::Run,
            "Run benchmark",
            "graphics-benchmark-run",
        )
        .about(lang::get(
            "First shows the settings you choose. The benchmark then finds which extra settings help.",
        ))
    } else {
        button(
            BenchmarkAction::Stop,
            "Stop benchmark",
            "graphics-benchmark-stop",
        )
    };
    let mut groups = vec![Group {
        name: "Benchmark controls",
        rows: vec![
            Row::new(
                item(BenchmarkRow::Status),
                lang::get("Benchmark status"),
                Value::Read(status),
            ),
            run,
        ],
    }];
    if view.can_test_apis {
        groups[0].rows.push(
            button(
                BenchmarkAction::TestApis,
                "Test other graphics APIs",
                "graphics-benchmark-apis",
            )
            .about(lang::get(
                "Opens a second window for each, as changing API needs a restart.",
            )),
        );
    }
    if let Some(summary) = view.summary {
        let line = |i, name: &str, value: String| {
            Row::new(
                item(BenchmarkRow::Summary(i)),
                lang::get(name),
                Value::Read(value),
            )
        };
        let speed = line(
            0,
            "Your settings",
            lang::tr(
                "%s FPS | %s 1%% FPS",
                &[&summary.average.to_string(), &summary.low.to_string()],
            ),
        )
        .tint(fps_colour(summary.low));
        let limit = lang::get(match summary.limit {
            BenchmarkLimit::Cpu => "Processor",
            BenchmarkLimit::Gpu => "Graphics card",
            BenchmarkLimit::Even => "Both evenly",
            BenchmarkLimit::Unknown => "Unknown",
        });
        groups.push(Group {
            name: "What was measured",
            rows: vec![
                speed,
                line(1, "Held back by", limit),
                line(2, "Stutters", summary.stutters.to_string()),
            ],
        });
    }
    let mut rows = Vec::new();
    for (i, suggestion) in view.suggestions.iter().enumerate() {
        let name = lang::tr(
            "%s: +%s%% FPS",
            &[&suggestion_name(suggestion), &suggestion.gain.to_string()],
        );
        let toggle = Row::new(
            item(BenchmarkRow::Action(BenchmarkAction::Toggle(i))),
            name,
            Value::Switch(suggestion.on),
        )
        .about(lang::get(
            "Measured on its own: several together may gain less than their sum.",
        ));
        rows.push(toggle);
        if suggestion.pictures.is_some() {
            rows.push(
                Row::new(
                    item(BenchmarkRow::Action(BenchmarkAction::Compare(i))),
                    lang::tr("Compare pictures: %s", &[&suggestion_name(suggestion)]),
                    Value::Press,
                )
                .about(lang::get("Drag across the picture to see what changes.")),
            );
        }
    }
    if !rows.is_empty() {
        groups.push(Group {
            name: "Changes that would help",
            rows,
        });
    }
    page(groups)
}

fn page(groups: Vec<Group<Item>>) -> Sheet<Page, Item> {
    Sheet {
        id: Page::Benchmark,
        name: lang::get(NAME),
        about: lang::get(ABOUT),
        warning: None,
        groups,
        listed: true,
        heading: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suggestion_is_a_switch_with_its_gain_and_a_comparison_only_with_pictures() {
        let suggestion = |key: &str, pictures| BenchmarkSuggestion {
            key: key.into(),
            value: "8".into(),
            gain: 20,
            on: true,
            pictures,
        };
        let view = Arc::new(BenchmarkView {
            suggestions: vec![
                suggestion("simpleDistantChunks", Some(Default::default())),
                suggestion("graphicsApi", None),
            ],
            ..BenchmarkView::default()
        });
        let sheet = sheet(&view, None);
        let rows = &sheet.groups.last().unwrap().rows;
        let actions: Vec<_> = rows.iter().map(|r| r.id).collect();
        assert_eq!(
            actions,
            [
                BenchmarkAction::Toggle(0),
                BenchmarkAction::Compare(0),
                BenchmarkAction::Toggle(1)
            ]
            .map(|a| Item::Benchmark(BenchmarkRow::Action(a)))
        );
        assert_eq!(
            rows[0].name,
            "Simple distant chunks past 8 chunks: +20% FPS"
        );
        assert_eq!(rows[0].value, Value::Switch(true));
    }
}
