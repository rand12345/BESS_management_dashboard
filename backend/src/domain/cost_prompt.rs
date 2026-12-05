//! Owner-approved prompt. No timestamps or date ranges enter this formatter.
use super::cost::CostReport;

fn number(v: f64, decimals: usize) -> String {
    let s = format!("{v:.decimals$}");
    let (whole, fraction) = s.split_once('.').unwrap_or((&s, ""));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > usize::from(whole.starts_with('-')) && (whole.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if decimals > 0 {
        out.push('.');
        out.push_str(fraction);
    }
    out
}
fn energy(v: f64) -> String {
    number(v, 1)
}
fn pounds(v: f64) -> String {
    number(v / 100.0, 2)
}
fn plural(n: u64) -> &'static str {
    if n == 1 {
        ""
    } else {
        "s"
    }
}

pub fn cost_prompt(r: &CostReport, name: &str) -> Option<String> {
    let period = &r.period_label;
    let intro = "You write a short summary of a home solar and battery system's cost performance for its owner.";
    if !r.connected {
        let assumed = if r.assumed {
            "assumed to be"
        } else {
            "configured as"
        };
        let solar = if r.pv > 0.0 {
            format!("- Solar used in the home: {} kWh", energy(r.solar_used))
        } else {
            "- No solar generation recorded".into()
        };
        return Some(format!("{intro}\nRules: use only the figures given. Do not estimate, recalculate, compare with other periods, or give advice. Write 3 short sentences in plain British English, no headings or lists. Use £ and p as given.\nStart the first sentence with 'In {period},'. Never write dates or date ranges.\nSentence 1: the share of grid electricity bought off-peak versus peak. Sentence 2: what share of the home's peak-time use the battery supplied. Sentence 3: solar use, or that none was recorded. Mention that the tariff is not connected so costs are not shown.\n\nSite: {name}\nPeriod: {period}\n\nTariff: not connected, so costs are unavailable. Off-peak is {assumed} {}.\nFigures:\n- {} % of the {} kWh bought from the grid was off-peak; {} % was at peak times\n- Home used {} kWh in total, of which {} kWh was at peak times\n- The battery supplied {} kWh of the peak-time use ({} %)\n{solar}\nDo not mention money, pounds or savings. Never say energy was 'saved'; the battery 'supplied' energy.",
            r.offpeak_window,energy(r.offpeak_share),energy(r.imp),energy(if r.imp > 0.0 {100.0-r.offpeak_share} else {0.0}),energy(r.load),energy(r.load_peak),energy(r.battery_peak_kwh),energy(r.battery_peak_share)));
    }
    let (baseline, actual, saving, pct, solar, battery, hh, avg, off, peak) = (
        r.baseline_p?,
        r.actual_p?,
        r.saving_p?,
        r.saving_pct?,
        r.solar_value_p?,
        r.battery_value_p?,
        r.happy_hour_value_p?,
        r.average_p?,
        r.off_rate?,
        r.peak_rate?,
    );
    let changed = if r.rate_changed {
        " (current prices; prices changed during the period and each half-hour is costed at the price in force)"
    } else {
        ""
    };
    let mut lines = vec![format!("{intro}\nRules: use only the figures given. Lead with the money saved. Do not estimate, recalculate, compare with other periods, or give advice. Write 3 short sentences in plain British English, no headings or lists. Use £ and p as given.\nStart the first sentence with 'In {period},'. Never write dates or date ranges.\nSentence 1: the saving in pounds and as a percentage. Sentence 2: how much of it came from solar, from the battery storing off-peak energy, and from free Octopus Happy Hours if listed. Sentence 3: the share bought off-peak and the average price per kWh compared with the peak rate.\n\nSite: {name}\nPeriod: {period}\n\nTariff: {}, off-peak {off:.2}p/kWh, peak {peak:.2}p/kWh{changed}\nFigures:",r.tariff_name),
        format!("- Home used {} kWh; without solar and battery it would have cost £{}",energy(r.load),pounds(baseline)),
        format!("- Electricity actually bought cost £{}",pounds(actual)),
        format!("- Saving: £{} ({} % of the cost without solar and battery)",pounds(saving),energy(pct))];
    if solar != 0.0 {
        lines.push(format!(
            "- Of the saving, solar used in the home ({} kWh) was worth £{}",
            energy(r.solar_used),
            pounds(solar)
        ));
    }
    if battery != 0.0 {
        lines.push(format!("- Of the saving, storing cheap off-peak energy in the battery for peak times was worth £{} (after battery losses); {} kWh was supplied from the battery during peak hours",pounds(battery),energy(r.dis_peak)));
    }
    // Include Happy Hours in the savings split only when they saved at least 50p.
    // Bookings with little or no credited import can produce misleading copy.
    if r.happy_hours > 0 && hh >= 50.0 {
        lines.push(format!("- Of the saving, {} free-electricity Octopus Happy Hour{} booked {} worth £{} ({} kWh imported free)",r.happy_hours,plural(r.happy_hours),if r.happy_hours == 1 { "was" } else { "were" },pounds(hh),energy(r.happy_hour_kwh)));
    }
    if r.saving_sessions > 0 {
        lines.push(format!("- The automation also joined {} Octopus Saving Session{}; their rewards are paid separately in Octopoints and are not included",r.saving_sessions,plural(r.saving_sessions)));
    }
    lines.push(format!(
        "- {} % of the {} kWh bought from the grid was at the off-peak rate or free",
        energy(r.offpeak_share),
        energy(r.imp)
    ));
    lines.push(format!(
        "- Average price per kWh used in the home: {avg:.1}p (current peak rate {peak:.1}p)"
    ));
    Some(lines.join("\n"))
}
