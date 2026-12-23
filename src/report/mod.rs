mod period;

pub use period::{
    run_monthly_period, run_period, run_weekly_period, run_weekly_since, run_yearly_period,
};

use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate};
use serde_json::Value;

use crate::ctx::Ctx;
use crate::fields::{Column, Field, FieldSpec, FieldsConfig};
use crate::gh;
use crate::output::{Cell, emit_cells};
use crate::repos::{item_repo, repo_qualifiers};

/// The weekly/monthly/yearly commands' columns, in default order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PeriodField {
    Url,
    Date,
    Begin,
    End,
    Open,
    Closed,
}

impl Field for PeriodField {
    const ALL: &'static [Self] = &[
        PeriodField::Url,
        PeriodField::Date,
        PeriodField::Begin,
        PeriodField::End,
        PeriodField::Open,
        PeriodField::Closed,
    ];
    const COMMANDS: &'static str = "weekly/monthly/yearly";
    const CONFIG_KEY: &'static str = "period";

    fn name(self) -> &'static str {
        match self {
            PeriodField::Url => "url",
            PeriodField::Date => "date",
            PeriodField::Begin => "begin",
            PeriodField::End => "end",
            PeriodField::Open => "open",
            PeriodField::Closed => "closed",
        }
    }

    fn letter(self) -> char {
        match self {
            PeriodField::Url => 'u',
            PeriodField::Date => 'd',
            PeriodField::Begin => 'b',
            PeriodField::End => 'e',
            PeriodField::Open => 'o',
            PeriodField::Closed => 'c',
        }
    }

    fn configured_spec(fields_config: &FieldsConfig) -> Option<&FieldSpec> {
        fields_config.period.as_ref()
    }
}

/// Which kind of period a row covers — decides its link text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum PeriodKind {
    Week,
    Month,
    Year,
    /// An arbitrary `--since`/`--until` range.
    Custom,
}

/// Dutch month abbreviations, lowercase and without a period as usual in
/// Dutch (`mrt`, `mei`, `okt`), indexed by month - 1.
const DUTCH_MONTHS: [&str; 12] = [
    "jan", "feb", "mrt", "apr", "mei", "jun", "jul", "aug", "sep", "okt", "nov", "dec",
];

/// One repo's issue counts for one period. `closed` means created in the
/// period and closed *now*, not closed during the period.
struct PeriodRow<'a> {
    repo: &'a str,
    kind: PeriodKind,
    begin: NaiveDate,
    end: NaiveDate,
    open: u64,
    closed: u64,
}

/// The most count-only searches `period_counts` spends on counting each
/// period separately — kept under the search API's ~30 requests a minute.
const COUNT_SEARCH_BUDGET: usize = 24;

/// `(open, closed)` issue counts for each of `periods` (consecutive, in
/// chronological order) and, within a period, each of `ctx.repos` in order.
/// `closed` means created in the period and closed *now*.
///
/// The whole span is fetched in one paginated search and counted locally:
/// one search per period would trip the search API's rate limit on a
/// backfill. When the span has more issues than search's 1000-result cap,
/// each period is counted with two count-only searches per repo if that
/// stays within `COUNT_SEARCH_BUDGET`, and otherwise the span is fetched in
/// date-split pieces that each fit under the cap.
fn period_counts(ctx: &Ctx, periods: &[(NaiveDate, NaiveDate)]) -> Result<Vec<Vec<(u64, u64)>>> {
    let (Some(&(span_begin, _)), Some(&(_, span_end))) = (periods.first(), periods.last()) else {
        return Ok(Vec::new());
    };
    let items = match gh::all_items_within_cap(&span_query(ctx, span_begin, span_end), ctx.token())?
    {
        gh::CappedSearch::All(items) => items,
        gh::CappedSearch::OverCap { total_count } => {
            let count_searches = periods.len() * ctx.repos.len() * 2;
            if count_searches <= COUNT_SEARCH_BUDGET {
                eprintln!(
                    "note: {span_begin}..{span_end} has {total_count} issues, past the search \
                     API's {}-result cap — counting each period separately ({count_searches} searches)",
                    gh::SEARCH_RESULT_CAP
                );
                return periods
                    .iter()
                    .map(|&(begin, end)| {
                        ctx.repos
                            .iter()
                            .map(|repo| repo_counts(ctx, repo, begin, end))
                            .collect()
                    })
                    .collect();
            }
            eprintln!(
                "note: {span_begin}..{span_end} has {total_count} issues, past the search \
                 API's {}-result cap — fetching it in smaller date ranges",
                gh::SEARCH_RESULT_CAP
            );
            let mut items = Vec::new();
            fetch_over_cap_span(ctx, span_begin, span_end, &mut items)?;
            items
        }
    };
    Ok(periods
        .iter()
        .map(|&(begin, end)| {
            ctx.repos
                .iter()
                .map(|repo| counts_in_range(&items, repo, begin, end))
                .collect()
        })
        .collect())
}

/// Every repo's issues created in `begin..end`, in one search query.
fn span_query(ctx: &Ctx, begin: NaiveDate, end: NaiveDate) -> String {
    format!(
        "{} is:issue created:{begin}..{end}",
        repo_qualifiers(&ctx.repos)
    )
}

/// `repo`'s issues created in `begin..end` that are open and closed now,
/// from two count-only searches — exact however many there are.
pub(crate) fn repo_counts(
    ctx: &Ctx,
    repo: &str,
    begin: NaiveDate,
    end: NaiveDate,
) -> Result<(u64, u64)> {
    let open_q = format!("repo:{repo} is:issue is:open created:{begin}..{end}");
    let closed_q = format!("repo:{repo} is:issue is:closed created:{begin}..{end}");
    Ok((
        gh::total_count(&open_q, ctx.token())?,
        gh::total_count(&closed_q, ctx.token())?,
    ))
}

/// Adds to `items` every issue created in `begin..end`, a span known to have
/// more than search's 1000-result cap: it is halved by date, and each half
/// fetched whole when it fits under the cap and halved again when it doesn't.
fn fetch_over_cap_span(
    ctx: &Ctx,
    begin: NaiveDate,
    end: NaiveDate,
    items: &mut Vec<Value>,
) -> Result<()> {
    if begin == end {
        eprintln!(
            "warning: {begin} alone has more issues than the search API's {}-result cap — \
             its counts are undercounted",
            gh::SEARCH_RESULT_CAP
        );
        items.extend(gh::all_items(&span_query(ctx, begin, end), ctx.token())?);
        return Ok(());
    }
    let middle = begin + Duration::days((end - begin).num_days() / 2);
    for (half_begin, half_end) in [(begin, middle), (middle + Duration::days(1), end)] {
        match gh::all_items_within_cap(&span_query(ctx, half_begin, half_end), ctx.token())? {
            gh::CappedSearch::All(half_items) => items.extend(half_items),
            gh::CappedSearch::OverCap { .. } => {
                fetch_over_cap_span(ctx, half_begin, half_end, items)?
            }
        }
    }
    Ok(())
}

/// Prints one `print_period_row` line per period per repo, from `counts` as
/// `period_counts` returns them for `periods` — periods newest-first unless
/// `chronological` requests oldest-first, and within a period the repos in
/// the order given.
fn print_rows(
    ctx: &Ctx,
    columns: &[Column<PeriodField>],
    kind: PeriodKind,
    periods: &[(NaiveDate, NaiveDate)],
    counts: &[Vec<(u64, u64)>],
    chronological: bool,
) {
    let mut rows: Vec<_> = periods.iter().zip(counts).collect();
    if !chronological {
        rows.reverse();
    }
    for (&(begin, end), repo_counts) in rows {
        for (repo, &(open, closed)) in ctx.repos.iter().zip(repo_counts) {
            let row = PeriodRow {
                repo,
                kind,
                begin,
                end,
                open,
                closed,
            };
            print_period_row(ctx, columns, &row);
        }
    }
}

/// Counts, among already-fetched issue-search items, how many from `repo`
/// were created within `begin..end` and are currently open vs. closed.
fn counts_in_range(items: &[Value], repo: &str, begin: NaiveDate, end: NaiveDate) -> (u64, u64) {
    let (mut open, mut closed) = (0u64, 0u64);
    for item in items {
        let created_in_range =
            gh::created_date(item).is_some_and(|created| (begin..=end).contains(&created));
        if !created_in_range || !item_repo(item).eq_ignore_ascii_case(repo) {
            continue;
        }
        match item["state"].as_str() {
            Some("open") => open += 1,
            Some("closed") => closed += 1,
            _ => {}
        }
    }
    (open, closed)
}

fn print_period_row(ctx: &Ctx, columns: &[Column<PeriodField>], row: &PeriodRow) {
    let cells: Vec<Cell> = columns
        .iter()
        .map(|column| match column {
            Column::Blank => Cell::empty(),
            Column::Field(field) => Cell::plain(period_cell_text(ctx, *field, row)),
        })
        .collect();
    emit_cells(&cells, false);
}

fn period_cell_text(ctx: &Ctx, field: PeriodField, row: &PeriodRow) -> String {
    match field {
        PeriodField::Url => period_link(ctx, row),
        PeriodField::Date => ctx.today.to_string(),
        PeriodField::Begin => row.begin.to_string(),
        PeriodField::End => row.end.to_string(),
        PeriodField::Open => row.open.to_string(),
        PeriodField::Closed => row.closed.to_string(),
    }
}

/// The period's GitHub search for its still-open issues, labelled `<year>`
/// for a year, `<year> <Dutch month>` for a month, and `begin..end`
/// otherwise — prefixed with the repo when several are listed, since a
/// markdown/hyperlink label otherwise wouldn't say which repo the row is for.
fn period_link(ctx: &Ctx, row: &PeriodRow) -> String {
    let PeriodRow {
        repo, begin, end, ..
    } = row;
    let search_url = format!(
        "https://github.com/{repo}/issues?q=is%3Aissue%20is%3Aopen%20created%3A{begin}..{end}"
    );
    let period = period_label(row);
    let label = if ctx.repos.len() > 1 {
        format!("{repo} {period}")
    } else {
        period
    };
    ctx.link_style.format(&label, &search_url)
}

fn period_label(row: &PeriodRow) -> String {
    let PeriodRow {
        kind, begin, end, ..
    } = row;
    match kind {
        PeriodKind::Year => begin.year().to_string(),
        PeriodKind::Month => {
            format!("{} {}", begin.year(), DUTCH_MONTHS[begin.month0() as usize])
        }
        PeriodKind::Week | PeriodKind::Custom => format!("{begin}..{end}"),
    }
}
