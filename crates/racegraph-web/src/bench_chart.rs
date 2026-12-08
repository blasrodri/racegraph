//! Benchmark visualizations.
//!
//! The main chart is deliberately a forest plot: a benchmark decision is
//! about an effect size relative to zero and to the configured practical
//! effect threshold, with uncertainty shown rather than hidden behind a
//! single median. The sampled paired differences stay visible as points;
//! summary statistics do not replace them.

use crate::html_escape;

/// One row in a relative-change forest plot. All changes are fractions:
/// `0.03` means 3%.
#[derive(Debug, Clone, PartialEq)]
pub struct ForestEntry {
    pub label: String,
    pub median_change: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    pub eligible: bool,
}

/// Data needed for a standalone paired-benchmark report.
#[derive(Debug, Clone, PartialEq)]
pub struct BenchmarkChartData {
    pub candidate_id: String,
    pub profile: String,
    pub baseline_throughput: Vec<f64>,
    pub candidate_throughput: Vec<f64>,
    pub median_change: f64,
    pub ci_low: f64,
    pub ci_high: f64,
    /// Practical-effect threshold as a fraction (`0.03` means 3%).
    pub effect_threshold: f64,
    pub eligible: bool,
    pub decision: String,
}

fn finite(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

fn median(values: &[f64]) -> f64 {
    let mut values: Vec<f64> = values.iter().copied().map(finite).collect();
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(f64::total_cmp);
    let mid = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    }
}

fn pct(value: f64) -> String {
    format!("{:+.1}%", finite(value) * 100.0)
}

struct LinearScale {
    min: f64,
    max: f64,
    start: f64,
    width: f64,
}

impl LinearScale {
    fn new(values: &[f64], start: f64, width: f64) -> Self {
        let mut min = f64::INFINITY;
        let mut max = f64::NEG_INFINITY;
        for value in values.iter().copied().map(finite) {
            min = min.min(value);
            max = max.max(value);
        }
        if !min.is_finite() || !max.is_finite() {
            min = -0.01;
            max = 0.01;
        }
        if (max - min).abs() < f64::EPSILON {
            min -= 0.01;
            max += 0.01;
        }
        let padding = (max - min) * 0.08;
        Self {
            min: min - padding,
            max: max + padding,
            start,
            width,
        }
    }

    fn x(&self, value: f64) -> f64 {
        let value = finite(value).clamp(self.min, self.max);
        self.start + (value - self.min) / (self.max - self.min) * self.width
    }
}

/// A compact terminal forest bar. Zero and the practical-effect threshold
/// stay visible when they fall inside the scale; the median marker takes
/// precedence if symbols collide.
pub fn render_change_bar_ascii(
    median_change: f64,
    ci_low: f64,
    ci_high: f64,
    effect_threshold: f64,
) -> String {
    const WIDTH: usize = 51;
    let values = [median_change, ci_low, ci_high, 0.0, effect_threshold];
    let scale = LinearScale::new(&values, 0.0, (WIDTH - 1) as f64);
    let mut chars = vec![' '; WIDTH];
    let pos = |value: f64| scale.x(value).round() as usize;

    let low = pos(ci_low.min(ci_high));
    let high = pos(ci_low.max(ci_high));
    for cell in chars.iter_mut().take(high + 1).skip(low) {
        *cell = '─';
    }
    chars[low] = '[';
    chars[high] = ']';
    chars[pos(0.0)] = '│';
    chars[pos(effect_threshold)] = '┆';
    chars[pos(median_change)] = '●';

    let bar: String = chars.into_iter().collect();
    format!(
        "{} [{}] {}  median {}, 95% CI [{}, {}], effect threshold {}",
        pct(scale.min),
        bar,
        pct(scale.max),
        pct(median_change),
        pct(ci_low),
        pct(ci_high),
        pct(effect_threshold)
    )
}

fn decision_color(entry: &ForestEntry, effect_threshold: f64) -> &'static str {
    if entry.eligible && entry.ci_low > effect_threshold {
        "#16794c"
    } else if entry.ci_high < 0.0 {
        "#b42318"
    } else if entry.eligible {
        "#526174"
    } else {
        "#8a94a6"
    }
}

/// Render a standalone SVG forest plot of relative changes.
pub fn render_forest_svg(entries: &[ForestEntry], effect_threshold: f64) -> String {
    const WIDTH: f64 = 920.0;
    const LABEL_WIDTH: f64 = 215.0;
    const PLOT_WIDTH: f64 = 560.0;
    const TOP: f64 = 42.0;
    const ROW: f64 = 38.0;

    let height = TOP + 42.0 + entries.len().max(1) as f64 * ROW;
    let mut values = vec![0.0, effect_threshold];
    for entry in entries {
        values.extend([entry.median_change, entry.ci_low, entry.ci_high]);
    }
    let scale = LinearScale::new(&values, LABEL_WIDTH, PLOT_WIDTH);
    let zero_x = scale.x(0.0);
    let threshold_x = scale.x(effect_threshold);

    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH:.0}" height="{height:.0}" viewBox="0 0 {WIDTH:.0} {height:.0}" role="img" aria-label="Benchmark relative change forest plot">
<style>text{{font:13px system-ui,sans-serif;fill:#17202b}}.axis{{font-size:11px;fill:#526174}}.value{{font-size:12px}}.note{{font-size:11px;fill:#526174}}</style>
<rect width="100%" height="100%" fill="white"/>
<text x="0" y="22" font-size="16" font-weight="650">Relative throughput change</text>
<line x1="{zero_x:.1}" y1="34" x2="{zero_x:.1}" y2="{:.1}" stroke="#17202b" stroke-width="1"/>
<line x1="{threshold_x:.1}" y1="34" x2="{threshold_x:.1}" y2="{:.1}" stroke="#9a6a00" stroke-width="1" stroke-dasharray="4 3"/>
<text class="axis" x="{:.1}" y="36">0%</text>
<text class="axis" x="{:.1}" y="36">effect {}</text>"##,
        height - 30.0,
        height - 30.0,
        zero_x + 4.0,
        threshold_x + 4.0,
        pct(effect_threshold),
    );

    if entries.is_empty() {
        svg.push_str(r#"<text x="0" y="82">No benchmark candidates measured.</text>"#);
    }
    for (index, entry) in entries.iter().enumerate() {
        let y = TOP + 28.0 + index as f64 * ROW;
        let lo = scale.x(entry.ci_low.min(entry.ci_high));
        let hi = scale.x(entry.ci_low.max(entry.ci_high));
        let med = scale.x(entry.median_change);
        let color = decision_color(entry, effect_threshold);
        svg.push_str(&format!(
            r##"<text x="0" y="{:.1}">{}</text>
<line x1="{}" y1="{:.1}" x2="{}" y2="{:.1}" stroke="#b7c0cc" stroke-width="1"/>
<line x1="{lo:.1}" y1="{y:.1}" x2="{hi:.1}" y2="{y:.1}" stroke="{color}" stroke-width="3"/>
<line x1="{lo:.1}" y1="{:.1}" x2="{lo:.1}" y2="{:.1}" stroke="{color}" stroke-width="2"/>
<line x1="{hi:.1}" y1="{:.1}" x2="{hi:.1}" y2="{:.1}" stroke="{color}" stroke-width="2"/>
<circle cx="{med:.1}" cy="{y:.1}" r="5" fill="{color}"/>
<text class="value" x="{:.1}" y="{:.1}">{} [{}, {}]{}</text>"##,
            y + 4.0,
            html_escape(&entry.label),
            LABEL_WIDTH,
            height - 30.0,
            LABEL_WIDTH + PLOT_WIDTH,
            height - 30.0,
            y - 6.0,
            y + 6.0,
            y - 6.0,
            y + 6.0,
            LABEL_WIDTH + PLOT_WIDTH + 18.0,
            y + 4.0,
            pct(entry.median_change),
            pct(entry.ci_low),
            pct(entry.ci_high),
            if entry.eligible { "" } else { " (excluded)" },
        ));
    }

    for tick in 0..=4 {
        let value = scale.min + (scale.max - scale.min) * tick as f64 / 4.0;
        let x = scale.x(value);
        svg.push_str(&format!(
            r##"<text class="axis" x="{x:.1}" y="{:.1}" text-anchor="middle">{}</text>"##,
            height - 8.0,
            pct(value),
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// Per-trial relative differences for paired baseline/candidate samples.
pub fn paired_deltas(baseline: &[f64], candidate: &[f64]) -> Vec<f64> {
    baseline
        .iter()
        .zip(candidate.iter())
        .filter(|(base, _)| finite(**base) > 0.0)
        .map(|(base, cand)| (finite(*cand) - finite(*base)) / finite(*base))
        .collect()
}

/// Render paired trial differences with the median and confidence band.
pub fn render_paired_delta_svg(data: &BenchmarkChartData) -> String {
    const WIDTH: f64 = 920.0;
    const HEIGHT: f64 = 300.0;
    const LEFT: f64 = 76.0;
    const RIGHT: f64 = 24.0;
    const TOP: f64 = 42.0;
    const BOTTOM: f64 = 38.0;

    let deltas = paired_deltas(&data.baseline_throughput, &data.candidate_throughput);
    let mut values = vec![
        0.0,
        data.effect_threshold,
        data.median_change,
        data.ci_low,
        data.ci_high,
    ];
    values.extend(deltas.iter().copied());
    let mut min = values
        .iter()
        .copied()
        .map(finite)
        .fold(f64::INFINITY, f64::min);
    let mut max = values
        .iter()
        .copied()
        .map(finite)
        .fold(f64::NEG_INFINITY, f64::max);
    if !min.is_finite() || !max.is_finite() || (max - min).abs() < f64::EPSILON {
        min = -0.01;
        max = 0.01;
    }
    let pad = (max - min) * 0.1;
    min -= pad;
    max += pad;
    let plot_w = WIDTH - LEFT - RIGHT;
    let plot_h = HEIGHT - TOP - BOTTOM;
    let y = |value: f64| TOP + (max - finite(value).clamp(min, max)) / (max - min) * plot_h;
    let x = |idx: usize| {
        if deltas.len() <= 1 {
            LEFT + plot_w / 2.0
        } else {
            LEFT + idx as f64 / (deltas.len() - 1) as f64 * plot_w
        }
    };

    let y0 = y(0.0);
    let y_low = y(data.ci_low);
    let y_high = y(data.ci_high);
    let y_med = y(data.median_change);
    let y_thr = y(data.effect_threshold);
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{WIDTH:.0}" height="{HEIGHT:.0}" viewBox="0 0 {WIDTH:.0} {HEIGHT:.0}" role="img" aria-label="Paired benchmark trial differences">
<style>text{{font:13px system-ui,sans-serif;fill:#17202b}}.axis{{font-size:11px;fill:#526174}}</style>
<rect width="100%" height="100%" fill="white"/>
<text x="0" y="22" font-size="16" font-weight="650">Paired trials</text>
<rect x="{LEFT:.1}" y="{:.1}" width="{plot_w:.1}" height="{:.1}" fill="#eef3f1"/>
<line x1="{LEFT:.1}" y1="{y0:.1}" x2="{:.1}" y2="{y0:.1}" stroke="#17202b" stroke-width="1"/>
<line x1="{LEFT:.1}" y1="{y_thr:.1}" x2="{:.1}" y2="{y_thr:.1}" stroke="#9a6a00" stroke-width="1" stroke-dasharray="4 3"/>
<line x1="{LEFT:.1}" y1="{y_med:.1}" x2="{:.1}" y2="{y_med:.1}" stroke="#16794c" stroke-width="2"/>
<text class="axis" x="{:.1}" y="{:.1}">0%</text>
<text class="axis" x="{:.1}" y="{:.1}">trial (paired order)</text>"##,
        y_high.min(y_low),
        (y_low - y_high).abs(),
        LEFT + plot_w,
        LEFT + plot_w,
        LEFT + plot_w,
        LEFT + plot_w - 28.0,
        y0 - 6.0,
        LEFT + plot_w / 2.0 - 58.0,
        HEIGHT - 10.0,
    );

    for tick in 0..=4 {
        let value = min + (max - min) * tick as f64 / 4.0;
        svg.push_str(&format!(
            r##"<text class="axis" x="{:.1}" y="{:.1}" text-anchor="end">{}</text>"##,
            LEFT - 8.0,
            y(value) + 4.0,
            pct(value),
        ));
    }
    if deltas.is_empty() {
        svg.push_str(r#"<text x="76" y="165">No paired samples recorded.</text>"#);
    } else {
        let points: Vec<String> = deltas
            .iter()
            .enumerate()
            .map(|(i, delta)| {
                format!(
                    r##"<circle cx="{:.1}" cy="{:.1}" r="4" fill="#255f91" fill-opacity="0.82"><title>trial {}: {}</title></circle>"##,
                    x(i),
                    y(*delta),
                    i + 1,
                    pct(*delta),
                )
            })
            .collect();
        svg.push_str(&points.concat());
    }
    svg.push_str("</svg>");
    svg
}

fn interpretation(data: &BenchmarkChartData) -> &'static str {
    if !data.eligible {
        "Excluded from recommendation regardless of speed."
    } else if data.ci_low > data.effect_threshold {
        "Credible improvement: the whole confidence interval lies above the practical-effect threshold."
    } else if data.ci_high < 0.0 {
        "Credible regression: the whole confidence interval lies below zero."
    } else if data.ci_low <= 0.0 && data.ci_high >= 0.0 {
        "Indistinguishable from no change: the confidence interval includes zero."
    } else {
        "Positive, but not credibly above the practical-effect threshold."
    }
}

fn format_throughput(value: f64) -> String {
    let value = finite(value);
    if value >= 1_000_000.0 {
        format!("{:.2}M ops/s", value / 1_000_000.0)
    } else if value >= 1_000.0 {
        format!("{:.2}k ops/s", value / 1_000.0)
    } else {
        format!("{value:.1} ops/s")
    }
}

/// Render a complete, offline benchmark report page.
pub fn render_benchmark_report(data: &BenchmarkChartData) -> String {
    let candidate = html_escape(&data.candidate_id);
    let profile = html_escape(&data.profile);
    let decision = html_escape(&data.decision);
    let baseline_median = median(&data.baseline_throughput);
    let candidate_median = median(&data.candidate_throughput);
    let forest = render_forest_svg(
        &[ForestEntry {
            label: data.candidate_id.clone(),
            median_change: data.median_change,
            ci_low: data.ci_low,
            ci_high: data.ci_high,
            eligible: data.eligible,
        }],
        data.effect_threshold,
    );
    let paired = render_paired_delta_svg(data);
    format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Racegraph benchmark: {candidate}</title>
<style>
  body {{ font-family: system-ui, -apple-system, "Segoe UI", sans-serif; color: #17202b; margin: 32px auto; max-width: 980px; padding: 0 20px 48px; line-height: 1.45; }}
  h1 {{ font-size: 28px; margin: 0 0 4px; letter-spacing: 0; }}
  h2 {{ font-size: 19px; margin: 32px 0 8px; }}
  .meta, .note {{ color: #526174; }}
  .decision {{ display: inline-block; margin: 14px 0; padding: 6px 10px; border: 1px solid #9fb0a5; background: #eef3f1; font-weight: 650; }}
  .chart {{ overflow-x: auto; border-top: 1px solid #d7dee6; border-bottom: 1px solid #d7dee6; padding: 10px 0; }}
  table {{ border-collapse: collapse; width: 100%; margin: 12px 0; }}
  th, td {{ text-align: left; padding: 7px 10px; border-bottom: 1px solid #d7dee6; }}
  th {{ color: #3d4a5a; }}
  code {{ font-family: ui-monospace, "SF Mono", Consolas, monospace; }}
</style>
</head>
<body>
<h1>Benchmark report</h1>
<p class="meta">Candidate <code>{candidate}</code> · profile <code>{profile}</code> · paired trials: {}</p>
<div class="decision">Frontier decision: {decision}</div>
<p>{}</p>

<h2>Decision chart</h2>
<div class="chart">{forest}</div>
<p class="note">Points are median paired changes. Bars are the reported 95% confidence intervals. A recommendation requires the interval's lower bound to exceed the dashed practical-effect threshold.</p>

<h2>Measurements</h2>
<table>
<tr><th>Series</th><th>Median throughput</th><th>Samples</th></tr>
<tr><td>Baseline</td><td>{}</td><td>{}</td></tr>
<tr><td>Candidate</td><td>{}</td><td>{}</td></tr>
<tr><td>Paired change</td><td colspan="2">{} (95% CI [{}, {}])</td></tr>
</table>

<h2>Trial evidence</h2>
<div class="chart">{paired}</div>
<p class="note">Each point is one paired baseline/candidate trial in execution order. The shaded band is the confidence interval and the green line is the median change. Benchmark evidence does not establish correctness; model/test evidence remains separate.</p>
</body>
</html>"#,
        data.baseline_throughput
            .len()
            .min(data.candidate_throughput.len()),
        interpretation(data),
        format_throughput(baseline_median),
        data.baseline_throughput.len(),
        format_throughput(candidate_median),
        data.candidate_throughput.len(),
        pct(data.median_change),
        pct(data.ci_low),
        pct(data.ci_high),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_data() -> BenchmarkChartData {
        BenchmarkChartData {
            candidate_id: "c-<fast>".into(),
            profile: "contended & hot".into(),
            baseline_throughput: vec![100.0, 102.0, 98.0, 101.0],
            candidate_throughput: vec![108.0, 110.0, 107.0, 111.0],
            median_change: 0.082,
            ci_low: 0.041,
            ci_high: 0.119,
            effect_threshold: 0.03,
            eligible: true,
            decision: "recommend:c-<fast>".into(),
        }
    }

    #[test]
    fn report_has_charts_and_escapes_labels() {
        let html = render_benchmark_report(&sample_data());
        assert!(html.contains("Relative throughput change"));
        assert!(html.contains("Paired trials"));
        assert!(html.contains("Credible improvement"));
        assert!(html.contains("c-&lt;fast&gt;"));
        assert!(html.contains("contended &amp; hot"));
        assert!(!html.contains("<fast>"));
        assert_eq!(html.matches("<svg").count(), 2);
    }

    #[test]
    fn charts_tolerate_empty_and_non_finite_values() {
        let forest = render_forest_svg(&[], 0.03);
        assert!(forest.contains("No benchmark candidates measured"));

        let mut data = sample_data();
        data.baseline_throughput = vec![f64::NAN, 0.0];
        data.candidate_throughput = vec![f64::INFINITY];
        data.median_change = f64::NAN;
        data.ci_low = f64::INFINITY;
        data.ci_high = f64::NEG_INFINITY;
        let svg = render_paired_delta_svg(&data);
        assert!(!svg.contains("NaN"));
        assert!(!svg.contains("inf"));
    }

    #[test]
    fn ascii_bar_shows_interval_median_and_threshold() {
        let bar = render_change_bar_ascii(-0.015, -0.062, 0.017, 0.03);
        assert!(bar.contains("●"));
        assert!(bar.contains("median -1.5%"));
        assert!(bar.contains("95% CI [-6.2%, +1.7%]"));
        assert!(bar.contains("effect threshold +3.0%"));
    }
}
