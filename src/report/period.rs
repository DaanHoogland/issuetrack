use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate};

use super::{
    PeriodField, PeriodKind, PeriodRow, period_counts, print_period_row, print_rows, repo_counts,
};
use crate::ctx::Ctx;
use crate::dates::{
    calendar_year, check_range, last_completed_week, last_day_of_month, month_containing,
    next_month, week_containing,
};
use crate::fields::Column;

/// Appended to the out-of-range error for periods resolved from monthly/yearly
/// arguments, where a misread bare number is the likely cause.
const BARE_NUMBER_HINT: &str = " — a bare number is interpreted as \"N months/years back\", \
     not an absolute year; for an absolute year use e.g. `yearly 2021` or `monthly aug 2021`";

/// Prints one weekly row per completed Wednesday-through-Tuesday week, from
/// the week containing `since_date` through the most recently completed week.
pub fn run_weekly_since(ctx: &Ctx, since_date: NaiveDate, chronological: bool) -> Result<()> {
    let columns = ctx.columns::<PeriodField>()?;
    let today = ctx.today;
    let (_, last_end) = last_completed_week(today);
    let (span_begin, _) = week_containing(since_date);
    if span_begin > last_end {
        eprintln!("no completed weeks between {since_date} and {today}");
        return Ok(());
    }
    weekly_rows(ctx, &columns, span_begin, last_end, chronological)
}

/// Prints one weekly row per Wednesday-through-Tuesday week overlapping
/// `begin..end` — a single row when the period is exactly one week (the
/// `weekly` command's default), several when `--since`/`--until` cover a
/// wider range.
pub fn run_weekly_period(
    ctx: &Ctx,
    begin: NaiveDate,
    end: NaiveDate,
    chronological: bool,
) -> Result<()> {
    let columns = ctx.columns::<PeriodField>()?;
    check_range(begin, end, ctx.today, "")?;
    let (span_begin, _) = week_containing(begin);
    let (_, span_end) = week_containing(end);
    weekly_rows(ctx, &columns, span_begin, span_end, chronological)
}

/// Prints one row per Wednesday-through-Tuesday week from the week-aligned
/// `span_begin` through `span_end`.
fn weekly_rows(
    ctx: &Ctx,
    columns: &[Column<PeriodField>],
    span_begin: NaiveDate,
    span_end: NaiveDate,
    chronological: bool,
) -> Result<()> {
    let mut weeks = Vec::new();
    let (mut begin, mut end) = (span_begin, span_begin + Duration::days(6));
    while end <= span_end {
        weeks.push((begin, end));
        begin += Duration::days(7);
        end += Duration::days(7);
    }
    let counts = period_counts(ctx, &weeks)?;
    print_rows(
        ctx,
        columns,
        PeriodKind::Week,
        &weeks,
        &counts,
        chronological,
    );
    Ok(())
}

/// Prints one row per repo for `begin..end`, using two count-only searches
/// per repo (a combined query can't split counts by repo). `closed` means
/// created in the window and closed *now*, not closed during the window.
pub fn run_period(ctx: &Ctx, begin: NaiveDate, end: NaiveDate) -> Result<()> {
    let columns = ctx.columns::<PeriodField>()?;
    check_range(begin, end, ctx.today, BARE_NUMBER_HINT)?;

    for repo in &ctx.repos {
        let (open, closed) = repo_counts(ctx, repo, begin, end)?;
        let row = PeriodRow {
            repo,
            kind: PeriodKind::Custom,
            begin,
            end,
            open,
            closed,
        };
        print_period_row(ctx, &columns, &row);
    }

    Ok(())
}

/// Prints one row per calendar month overlapping `begin..end` — a single row
/// when the period is exactly one month (the `monthly` command's default),
/// several when `--since`/`--until` cover a wider range.
pub fn run_monthly_period(
    ctx: &Ctx,
    begin: NaiveDate,
    end: NaiveDate,
    chronological: bool,
) -> Result<()> {
    let columns = ctx.columns::<PeriodField>()?;
    check_range(begin, end, ctx.today, BARE_NUMBER_HINT)?;
    let (span_begin, _) = month_containing(begin);
    let (_, span_end) = month_containing(end);

    let mut months = Vec::new();
    let (mut year, mut month) = (span_begin.year(), span_begin.month());
    loop {
        let (month_begin, month_end) = (
            NaiveDate::from_ymd_opt(year, month, 1).expect("valid first-of-month date"),
            last_day_of_month(year, month),
        );
        months.push((month_begin, month_end));
        if month_end >= span_end {
            break;
        }
        (year, month) = next_month(year, month);
    }
    let counts = period_counts(ctx, &months)?;
    print_rows(
        ctx,
        &columns,
        PeriodKind::Month,
        &months,
        &counts,
        chronological,
    );
    Ok(())
}

/// Prints one row per calendar year overlapping `begin..end` — a single row
/// when the period is exactly one year (the `yearly` command's default),
/// several when `--since`/`--until` cover a wider range.
pub fn run_yearly_period(
    ctx: &Ctx,
    begin: NaiveDate,
    end: NaiveDate,
    chronological: bool,
) -> Result<()> {
    let columns = ctx.columns::<PeriodField>()?;
    check_range(begin, end, ctx.today, BARE_NUMBER_HINT)?;
    let years: Vec<_> = (begin.year()..=end.year()).map(calendar_year).collect();
    let counts = period_counts(ctx, &years)?;
    print_rows(
        ctx,
        &columns,
        PeriodKind::Year,
        &years,
        &counts,
        chronological,
    );
    Ok(())
}
