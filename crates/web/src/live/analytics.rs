//! `/analytics`: the figures of a period, its timeline, and the busiest
//! MCPs, tools and access tokens, cut in the viewer's time zone and kept
//! current while the page is open. A custom range is typed in a form
//! beside the toolbar. (`analytics_controller.ts`, prototypes
//! `09-analytics.html` and `09-analytics-empty.html`)

use std::time::Duration;

use chrono::Utc;
use prism::prelude::*;
use prism::ui;
use prism::{Div, InputEvent, Params, RequestKind, adaptive, rgb};
use serde_json::{Map, Value};

use crate::live::bridge::Viewer;
use crate::live::chrome::{
    Look, MOBILE_WIDTH, Tone, app_screen, banner, card, card_header, cell_text, chip, color,
    empty_state, field, icon_button, input_box, kpi_card, link_pill, live_switch, page_header,
    pill, show_flashes, table_heading,
};
use crate::live::viewer;
use crate::routes::analytics::{
    Analytics, AnalyticsRequest, Breakdown, CustomRangeFields, Range, load, preset_range_address,
};
use crate::views::charts::{fixed_1, number};

/// How often the figures are read again while the live refresh is on.
const REFRESH: Duration = Duration::from_secs(30);

/// The calls line: a blue that keeps its hue in both modes (the brand
/// slate reads grey on a chart).
fn calls_color() -> prism::Color {
    adaptive(rgb(0x0e8fbc), rgb(0x2ca9d6))
}

/// The errors line, in the critical tone the error badges wear.
fn errors_color() -> prism::Color {
    adaptive(rgb(0xd92d20), rgb(0xf0554a))
}

pub struct AnalyticsScreen {
    viewer: Option<Viewer>,
    request: AnalyticsRequest,
    analytics: Option<Analytics>,
    error: Option<String>,
    live: bool,
    /// The custom range form, while it is open: what is typed in it.
    custom: Option<CustomRangeFields>,
    custom_error: Option<&'static str>,
}

/// What a member who does not administer the team is told.
const ADMIN_REQUIRED: &str = "Admin access required";

fn read(viewer: &Viewer, request: &AnalyticsRequest) -> Result<Analytics, String> {
    if viewer.user().is_none() {
        return Err("Sign in to see this page".into());
    }
    let team = viewer.admin_team_now().ok_or(ADMIN_REQUIRED)?;
    viewer
        .block_on(load(&viewer.state, team.team.id, request))
        .map_err(|error| error.to_string())
}

fn input_of(address: &str) -> Map<String, Value> {
    address
        .split_once('?')
        .map(|(_, query)| crate::input::parse_query(query))
        .unwrap_or_default()
}

pub fn build(cx: &mut App, params: &Params) -> Entity<AnalyticsScreen> {
    let viewer = viewer(cx).map(|viewer| (*viewer).clone());
    let mut input = Map::new();
    for (name, value) in params.query_pairs() {
        input.insert(name.clone(), Value::String(value.clone()));
    }
    let browser_zone = viewer.as_ref().and_then(Viewer::browser_zone);
    // The address of a page load passed its guard; one the app opened may
    // not have, and is read as the default period.
    let request = AnalyticsRequest::read(&input, browser_zone.as_deref())
        .or_else(|_| AnalyticsRequest::read(&Map::new(), browser_zone.as_deref()))
        .expect("an empty address is a valid one");
    let (analytics, error) = match viewer.as_ref().map(|viewer| read(viewer, &request)) {
        Some(Ok(analytics)) => (Some(analytics), None),
        Some(Err(error)) => (None, Some(error)),
        None => (None, Some("Sign in to see this page".into())),
    };
    let (custom, custom_error) = match &analytics {
        Some(analytics) if analytics.custom_open => {
            (Some(analytics.custom.clone()), analytics.custom_error)
        }
        _ => (None, None),
    };
    // A range the form asked for and that was refused.
    if custom_error.is_some() && cx.page_request().is_some() {
        cx.set_page_status(422);
    }
    show_flashes(cx);
    let live = cx
        .request()
        .is_some_and(|request| request.kind == RequestKind::Socket);
    cx.new_entity(move |cx| {
        if live {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.sleep(REFRESH).await;
                    let Some(on) =
                        cx.update_entity(&this, |screen: &mut AnalyticsScreen, _| screen.live)
                    else {
                        return;
                    };
                    if on {
                        cx.update_entity(&this, |screen, cx| screen.reload(cx));
                    }
                }
            })
            .cancel_on_release();
        }
        AnalyticsScreen {
            viewer,
            request,
            analytics,
            error,
            live: true,
            custom,
            custom_error,
        }
    })
}

impl AnalyticsScreen {
    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.clone() else {
            return;
        };
        let request = self.request.clone();
        cx.spawn(async move |this, cx| {
            let analytics = cx.background(move || read(&viewer, &request)).await;
            cx.update_entity(&this, |screen, _| match analytics {
                Ok(analytics) => {
                    screen.analytics = Some(analytics);
                    screen.error = None;
                }
                Err(error) => {
                    screen.analytics = None;
                    screen.error = Some(error);
                }
            });
        });
    }

    /// Shows the period of `address`: the address follows, the page reads again.
    fn go(&mut self, address: &str, cx: &mut Context<Self>) {
        let input = input_of(address);
        let Ok(request) = AnalyticsRequest::read(&input, None) else {
            return;
        };
        let pairs: Vec<(String, String)> = input
            .iter()
            .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_string())))
            .collect();
        cx.replace_query(
            pairs
                .iter()
                .map(|(name, value)| (name.as_str(), value.as_str())),
        );
        self.request = request;
        self.custom = None;
        self.custom_error = None;
        self.reload(cx);
    }

    fn open_custom(&mut self, cx: &mut Context<Self>) {
        if let Some(analytics) = &self.analytics {
            self.custom = Some(CustomRangeFields::of(
                &analytics.config.start,
                &analytics.config.end,
            ));
            self.custom_error = None;
            cx.notify();
        }
    }

    fn edit_custom(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut CustomRangeFields)) {
        if let Some(fields) = self.custom.as_mut() {
            change(fields);
            cx.notify();
        }
    }

    /// Applies the custom range typed in the form, or says why it cannot.
    fn apply_custom(&mut self, cx: &mut Context<Self>) {
        let Some(fields) = self.custom.clone() else {
            return;
        };
        let blank = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
        let asked = AnalyticsRequest {
            custom: Some(CustomRangeFields {
                start_date: blank(fields.start_date.map(|v| v.trim().to_string())),
                start_time: blank(fields.start_time.map(|v| v.trim().to_string())),
                end_date: blank(fields.end_date.map(|v| v.trim().to_string())),
                end_time: blank(fields.end_time.map(|v| v.trim().to_string())),
            }),
            ..self.request.clone()
        };
        match asked.applied(Utc::now()) {
            Some(Ok(address)) => self.go(&address, cx),
            Some(Err(message)) => {
                self.custom_error = Some(message);
                cx.notify();
            }
            None => {}
        }
    }
}

fn ranges(
    screen: &AnalyticsScreen,
    analytics: &Analytics,
    cx: &mut Context<AnalyticsScreen>,
) -> Div {
    let current = analytics.config.range;
    let presets = [
        (Range::Hours24, "Last 24 hours"),
        (Range::Days7, "Last 7 days"),
        (Range::Days30, "Last 30 days"),
    ];
    let label = presets
        .iter()
        .find(|(range, _)| *range == current)
        .map_or("Custom range", |(_, label)| *label);
    let mut menu = Menu::titled("Analytics time range");
    for (range, label) in presets {
        let address = preset_range_address(range, &analytics.time_zone);
        menu = menu.item(
            MenuItem::new(label)
                .checked(range == current)
                .on_select(cx.listener(move |this, _, cx| this.go(&address, cx))),
        );
    }
    menu = menu.separator().item(
        MenuItem::new("Custom range…")
            .checked(current == Range::Custom)
            .on_select(cx.listener(|this, _, cx| this.open_custom(cx))),
    );
    div()
        .attr("data-section", "toolbar")
        .flex_row()
        .flex_wrap()
        .items_center()
        .gap(8.)
        .min_w(0.)
        .child(
            chip(label, None)
                .attr("data-range", current.as_str())
                .attr("data-timezone", analytics.time_zone.clone())
                .on_click_menu(menu),
        )
        .when(current == Range::Custom, |bar| {
            bar.child(
                text(format!(
                    "{} – {}",
                    analytics.config.start.format("%d/%m/%Y %H:%M"),
                    analytics.config.end.format("%d/%m/%Y %H:%M")
                ))
                .attr("data-custom-range", analytics.address.clone())
                .text_size(13.)
                .line_height(20.)
                .nowrap()
                .text_color(color::text_secondary()),
            )
        })
        .child(div().ml_auto().child(live_switch(
            REFRESH.as_secs(),
            screen.live,
            cx.listener(|this, _, cx| {
                this.live = !this.live;
                if this.live {
                    this.reload(cx);
                }
                cx.notify();
            }),
        )))
}

/// The custom range form: dates and times on the clock of the zone named
/// in its subtitle.
fn custom_form(
    fields: &CustomRangeFields,
    error: Option<&str>,
    analytics: &Analytics,
    cx: &mut Context<AnalyticsScreen>,
) -> Div {
    type Setter = fn(&mut CustomRangeFields, String);
    let input = |name: &'static str,
                 label: &'static str,
                 placeholder: &'static str,
                 value: &Option<String>,
                 set: Setter,
                 invalid: bool,
                 cx: &mut Context<AnalyticsScreen>| {
        field(
            name,
            label,
            input_box(invalid)
                .attr("data-testid", format!("custom-{name}"))
                .placeholder(placeholder)
                .accessibility_label(label)
                .max_length(10)
                .value(value.clone().unwrap_or_default())
                .on_input(cx.listener(move |this, e: &InputEvent, cx| {
                    let value = e.value.clone();
                    this.edit_custom(cx, |fields| set(fields, value));
                }))
                .on_submit(cx.listener(|this, _, cx| this.apply_custom(cx))),
            None,
            None,
        )
    };
    let invalid = error.is_some();
    let grid = div()
        .grid()
        .cols(2)
        .at_width(MOBILE_WIDTH, |s| s.cols(4))
        .gap(12.)
        .child(input(
            "startDate",
            "Start date",
            "YYYY-MM-DD",
            &fields.start_date,
            |fields, value| fields.start_date = Some(value),
            invalid,
            cx,
        ))
        .child(input(
            "startTime",
            "Start time",
            "HH:MM",
            &fields.start_time,
            |fields, value| fields.start_time = Some(value),
            invalid,
            cx,
        ))
        .child(input(
            "endDate",
            "End date",
            "YYYY-MM-DD",
            &fields.end_date,
            |fields, value| fields.end_date = Some(value),
            invalid,
            cx,
        ))
        .child(input(
            "endTime",
            "End time",
            "HH:MM",
            &fields.end_time,
            |fields, value| fields.end_time = Some(value),
            invalid,
            cx,
        ));
    card()
        .attr("data-section", "custom-range")
        .child(
            card_header(
                "Custom analytics range",
                Some(format!(
                    "Choose exact times in {}",
                    analytics.time_zone_label
                )),
            )
            .child(
                icon_button("x", "Close").on_click(cx.listener(|this, _, cx| {
                    this.custom = None;
                    this.custom_error = None;
                    cx.notify();
                })),
            ),
        )
        .child(
            div()
                .flex_col()
                .gap(12.)
                .p(20.)
                .child(grid)
                .when_some(error, |body, message| {
                    body.child(
                        text(message.to_string())
                            .attr("data-error", "custom-range")
                            .text_size(12.)
                            .line_height(16.)
                            .text_color(color::text_critical()),
                    )
                }),
        )
        .child(
            div()
                .flex_row()
                .justify_end()
                .gap(8.)
                .px(20.)
                .py(14.)
                .border_top(1., color::border_secondary())
                .child(pill("Cancel", Look::Secondary, None).on_click(cx.listener(
                    |this, _, cx| {
                        this.custom = None;
                        this.custom_error = None;
                        cx.notify();
                    },
                )))
                .child(
                    pill("Apply range", Look::Primary, None)
                        .attr("data-action", "apply-range")
                        .on_click(cx.listener(|this, _, cx| this.apply_custom(cx))),
                ),
        )
}

fn kpis(analytics: &Analytics) -> Div {
    let metrics = &analytics.metrics;
    // Without a call to compute it from, a rate is unknown, not zero.
    let known = metrics.total > 0;
    div()
        .attr("data-section", "kpis")
        .grid()
        // Two by two in a narrow window (`.grid--4.grid--keep-2`).
        .cols(2)
        .gap(12.)
        .at_width(MOBILE_WIDTH, |s| s.cols(4).gap(16.))
        .child(kpi_card("Tool calls", Some(number(metrics.total))))
        .child(kpi_card(
            "Success rate",
            known.then(|| format!("{}%", fixed_1(metrics.success_rate()))),
        ))
        .child(kpi_card(
            "Error rate",
            known.then(|| format!("{}%", fixed_1(metrics.error_rate()))),
        ))
        .child(kpi_card(
            "Avg. duration",
            known.then(|| format!("{} ms", number(metrics.average_duration_ms))),
        ))
}

/// Whole-number y ticks for a count axis: about four steps of 1, 2 or 5
/// times a power of ten, the top one at or above `max`.
fn count_ticks(max: i64) -> (i64, i64) {
    let rough = (max.max(1) as f64 / 4.).ceil().max(1.);
    let power = 10f64.powf(rough.log10().floor());
    let step = [1., 2., 5., 10.]
        .into_iter()
        .map(|factor| factor * power)
        .find(|candidate| *candidate >= rough)
        .unwrap_or(rough) as i64;
    let top = ((max.max(1) + step - 1) / step) * step;
    (step, top)
}

fn timeline(analytics: &Analytics) -> Div {
    let points = &analytics.timeline;
    let (step, top) = count_ticks(
        points
            .iter()
            .map(|point| point.calls.max(point.errors))
            .max()
            .unwrap_or(0),
    );
    let chart = ui::line_chart()
        .title("Calls and errors over the selected time range")
        .labels(points.iter().map(|point| point.label.clone()))
        .series("Calls", points.iter().map(|point| point.calls as f64))
        .color(calls_color())
        .series("Errors", points.iter().map(|point| point.errors as f64))
        .color(errors_color())
        .area()
        .points()
        .height(240.)
        .range(0., top as f64)
        .y_ticks((0..=top).step_by(step as usize).map(|tick| tick as f64))
        .format_y(|value| number(value.round() as i64));
    // The periods as text, for tests and for whoever reads the page without the chart.
    let summary: Vec<String> = points
        .iter()
        .map(|point| format!("{}|{}|{}", point.label, point.calls, point.errors))
        .collect();
    card()
        .attr("data-section", "timeline")
        .child(card_header(
            "Calls and errors over time",
            Some(format!(
                "Successful and failed tool-call attempts in {}",
                analytics.time_zone_label
            )),
        ))
        .child(
            div()
                .attr("data-timeline", summary.join(";"))
                .px(20.)
                .pt(16.)
                .pb(12.)
                .min_w(0.)
                .child(chart),
        )
}

fn ranking(id: &str, title: &str, rows: &[Breakdown], code: bool) -> Div {
    let card = card()
        .attr("data-section", id.to_string())
        .child(card_header(title, None));
    if rows.is_empty() {
        return card.child(
            div().p(20.).child(
                text("No data for this period.")
                    .text_size(13.)
                    .line_height(20.)
                    .text_color(color::text_secondary()),
            ),
        );
    }
    let mut table = table()
        .w_full()
        .min_w(320.)
        .cell_padding(10., 8.)
        .separators()
        .separator_color(color::border_secondary())
        .column(table_heading("Name").min_width(120.))
        .column(table_heading("Calls").width(68.).align_end())
        .column(table_heading("Errors").width(68.).align_end())
        .column(table_heading("Avg.").width(84.).align_end());
    for row in rows {
        let name = cell_text(row.label.clone()).text_color(color::text());
        table = table.row(
            prism::row()
                .key(row.label.clone())
                .child(cell(if code {
                    name.text_size(12.).font_mono()
                } else {
                    name.medium()
                }))
                .child(cell(
                    cell_text(number(row.total))
                        .tabular_nums()
                        .text_right()
                        .text_color(color::text()),
                ))
                .child(cell(
                    cell_text(number(row.errors))
                        .tabular_nums()
                        .text_right()
                        .text_color(color::text_secondary()),
                ))
                .child(cell(
                    cell_text(format!("{} ms", number(row.average_duration_ms)))
                        .tabular_nums()
                        .text_right()
                        .text_color(color::text_secondary()),
                )),
        );
    }
    card.child(
        scroll_x().child(
            div()
                .attr("data-table", id.to_string())
                .w_full()
                .child(table),
        ),
    )
}

impl Render for AnalyticsScreen {
    fn render(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(viewer) = self.viewer.clone() else {
            return screen("Analytics").child(text("Sign in to see this page"));
        };
        let mut content = div().flex_col().gap(24.);
        let Some(analytics) = self.analytics.clone() else {
            let error = self.error.clone().unwrap_or_default();
            return app_screen(
                &viewer,
                "/analytics",
                "Analytics",
                content.child(banner(Tone::Critical, error, None)),
                cx,
            );
        };
        if analytics.logging_off {
            content = content.child(
                banner(
                    Tone::Warning,
                    "Call logging is off",
                    Some("Analytics includes retained records only. Enable logging in Settings to collect new data.".into()),
                )
                .attr("data-section", "logging-off"),
            );
        }
        content = content
            .child(
                page_header(
                    "Analytics",
                    "Track gateway usage, reliability, and tool-call latency.",
                )
                .child(link_pill("View logs", "/logs", Look::Secondary, None)),
            )
            .child(ranges(self, &analytics, cx));
        if let Some(fields) = self.custom.clone() {
            content = content.child(custom_form(&fields, self.custom_error, &analytics, cx));
        }
        content = content.child(kpis(&analytics));
        if analytics.metrics.total == 0 {
            // One empty state stands for the chart and the three rankings:
            // none of them has a row when the period has no call.
            content = content.child(card().attr("data-section", "empty").child(empty_state(
                "chart-column",
                "No calls in this period",
                "Choose another time range or make a tool call through the MCP gateway.",
            )));
        } else {
            content = content.child(timeline(&analytics)).child(
                div()
                    .attr("data-section", "rankings")
                    .grid()
                    .cols(1)
                    .at_width(MOBILE_WIDTH, |s| s.cols(3))
                    .items_start()
                    .gap(16.)
                    .child(ranking("top-mcps", "Top MCPs", &analytics.top_mcps, false))
                    .child(ranking(
                        "top-tools",
                        "Top tools",
                        &analytics.top_tools,
                        true,
                    ))
                    .child(ranking(
                        "top-tokens",
                        "Top access tokens",
                        &analytics.top_tokens,
                        false,
                    )),
            );
        }
        app_screen(&viewer, "/analytics", "Analytics", content, cx)
    }
}
