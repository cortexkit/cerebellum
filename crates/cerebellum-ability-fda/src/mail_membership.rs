//! Apple Mail keeps Gmail messages in a home mailbox (often All Mail),
//! with Inbox and other label memberships in a separate relation.

use std::collections::BTreeSet;

use cerebellum_ability::mailboxes::{account_id, covering_account};
use cerebellum_macos::ability_store::{SqliteReader, SqliteResult};

use super::{borrowed_text, manifest, row_limit, sql_error, Result, FAILED, MAX_LISTED_ROWS};

pub(super) const SPARSE_LABEL_LIMIT: i64 = 5_000;
pub(super) const LABEL_COUNT: &str = "SELECT COUNT(*) FROM
    (SELECT 1 FROM main.labels l WHERE l.mailbox_id = ?1 LIMIT ?2)";

#[derive(PartialEq, Eq, Debug)]
pub(super) enum LabelRows {
    None,
    Sparse,
    Dense,
}

pub(super) fn label_rows(reader: &SqliteReader, mailbox: i64, limit: i64) -> Result<LabelRows> {
    // Few labels are cheap to read and sort, even without a reverse index.
    // For dense labels it's cheaper to walk messages in date order and stop
    // at a full page. Only count enough to distinguish the two cases.
    let mut count: i64 = 0;
    reader
        .query(LABEL_COUNT, (mailbox, limit + 1), |row| {
            count = row.get(0)?;
            Ok(())
        })
        .map_err(sql_error)?;
    Ok(if count == 0 {
        LabelRows::None
    } else if count <= limit {
        LabelRows::Sparse
    } else {
        LabelRows::Dense
    })
}

// Test the planner rather than depending on Apple's names for its indexes.
pub(super) fn seeks(detail: &str, alias: &str, prefix: &str) -> bool {
    detail
        .strip_prefix("SEARCH ")
        .and_then(|search| search.split_once(" USING "))
        .is_some_and(|(source, search)| {
            // SQLite can report decorrelated EXISTS probes as "l EXISTS".
            source.strip_suffix(" EXISTS").unwrap_or(source) == alias
                && !search.starts_with("AUTOMATIC ")
                && search
                    .rsplit_once(" (")
                    .is_some_and(|(_, keys)| keys.starts_with(prefix))
        })
}

pub(super) fn pair_seeks(detail: &str) -> bool {
    seeks(detail, "l", "message_id=? AND mailbox_id=?")
        || seeks(detail, "l", "mailbox_id=? AND message_id=?")
}

fn eligible_home(home: &str, target_account: &str) -> bool {
    // Apply the same exclusions as an account pick, including localized and
    // percent-encoded folders. An Inbox label must not make junk readable.
    covering_account(home).as_deref() == Some(target_account)
}

pub(super) fn readable_label(
    reader: &SqliteReader,
    rowid: i64,
    home: &str,
    readable: &BTreeSet<String>,
) -> SqliteResult<Option<String>> {
    let Some(account) = covering_account(home) else {
        return Ok(None);
    };
    if !manifest::has_mail_labels(reader)? {
        return Ok(None);
    }
    let mut label = None;
    reader.query(
        "SELECT b.url FROM main.labels l JOIN main.mailboxes b ON b.ROWID = l.mailbox_id
         WHERE l.message_id = ?1",
        [rowid],
        |row| {
            if let Some(url) = borrowed_text(row, 0)? {
                if readable.contains(url)
                    && account_id(url).as_deref() == Some(account.as_str())
                    && label
                        .as_ref()
                        .is_none_or(|first: &String| url < first.as_str())
                {
                    label = Some(url.to_owned());
                }
            }
            Ok(())
        },
    )?;
    Ok(label)
}

fn home_mailboxes(reader: &SqliteReader, account: &str, target: i64) -> Result<Vec<i64>> {
    let mut homes = Vec::new();
    let mut listed = 0;
    reader
        .query(manifest::MAIL_ACCOUNT_MAILBOXES, [row_limit()], |row| {
            listed += 1;
            if let Some(url) = borrowed_text(row, 1)? {
                let id = row.get(0)?;
                if id != target && eligible_home(url, account) {
                    homes.push(id);
                }
            }
            Ok(())
        })
        .map_err(sql_error)?;
    if listed > MAX_LISTED_ROWS {
        return Err(FAILED);
    }
    homes.sort_unstable();
    Ok(homes)
}

const MIN_SECONDS: i64 = i64::MIN / 1000;
const MAX_SECONDS: i64 = i64::MAX / 1000;
const HOME: &str = "SELECT m.ROWID AS message_id, m.date_received FROM main.messages m
    WHERE m.mailbox = ?1 AND (m.deleted IS NULL OR m.deleted = 0) MEMBERSHIP";

type Hit = (i64, Option<i64>);

#[derive(Clone, Copy)]
pub(super) struct Page<'a> {
    pub(super) since: Option<i64>,
    pub(super) resumes: bool,
    pub(super) after_ms: Option<i64>,
    pub(super) after_id: Option<&'a str>,
    pub(super) fetch: i64,
}

pub(super) fn page_ids(
    reader: &SqliteReader,
    mailbox: &str,
    page: &Page<'_>,
    sparse_limit: i64,
) -> Result<Option<Vec<i64>>> {
    if !manifest::has_mail_labels(reader).map_err(sql_error)? {
        return Ok(None);
    }
    let Some(account) = account_id(mailbox) else {
        return Ok(None);
    };
    let mut target = None;
    reader
        .query(
            "SELECT ROWID FROM main.mailboxes WHERE url = ?1 COLLATE BINARY",
            [mailbox],
            |row| {
                target = Some(row.get(0)?);
                Ok(())
            },
        )
        .map_err(sql_error)?;
    let target = target.ok_or(FAILED)?;
    let label_rows = label_rows(reader, target, sparse_limit)?;
    if label_rows == LabelRows::None {
        return Ok(None);
    }
    let homes = home_mailboxes(reader, &account, target)?;
    if homes.is_empty() {
        return Ok(None);
    }
    let mut hits = home_page(reader, target, target, page, false)?;
    if label_rows == LabelRows::Sparse {
        reverse_page(reader, target, &homes, page, &mut hits)?;
        keep_page(&mut hits, page.fetch);
    } else {
        // A dense label can fill the page by probing only the newest home rows.
        for home in homes {
            let mut probe = *page;
            if hits.len() == page.fetch as usize {
                // A stream cannot displace the current last row with an
                // earlier timestamp, but it can still win a tie.
                probe.since = probe.since.max(hits.last().and_then(|hit| hit.1));
            }
            hits.extend(home_page(reader, home, target, &probe, true)?);
            keep_page(&mut hits, page.fetch);
        }
    }
    Ok(Some(hits.into_iter().map(|(id, _)| id).collect()))
}

fn keep_page(hits: &mut Vec<Hit>, fetch: i64) {
    hits.sort_by_cached_key(|&(id, ms)| (std::cmp::Reverse(ms), id.to_string()));
    hits.dedup();
    hits.truncate(fetch as usize);
}

fn reverse_page(
    reader: &SqliteReader,
    target: i64,
    homes: &[i64],
    page: &Page<'_>,
    hits: &mut Vec<Hit>,
) -> Result<()> {
    // Count and read share a snapshot, so this never sorts more than the
    // sparse label limit. Filtering here avoids a SQL list of every home ID.
    reader
        .query(manifest::MAIL_LABEL_PAGE, [target], |row| {
            if row
                .get::<_, Option<i64>>(2)?
                .is_some_and(|home| homes.binary_search(&home).is_ok())
            {
                let id: i64 = row.get(0)?;
                let ms = row
                    .get::<_, Option<i64>>(1)?
                    .and_then(manifest::mail_date_ms);
                let since = page
                    .since
                    .is_none_or(|since| ms.is_some_and(|ms| ms >= since));
                let after = !page.resumes
                    || ms < page.after_ms
                    || (ms == page.after_ms
                        && page
                            .after_id
                            .is_some_and(|after| id.to_string().as_str() > after));
                if since && after {
                    hits.push((id, ms));
                }
            }
            Ok(())
        })
        .map_err(sql_error)
}

fn home_page(
    reader: &SqliteReader,
    home: i64,
    target: i64,
    page: &Page<'_>,
    labelled: bool,
) -> Result<Vec<Hit>> {
    let source = HOME.replace(
        "MEMBERSHIP",
        if labelled {
            manifest::MAIL_LABEL_MATCH
        } else {
            ""
        },
    );
    let mut hits = Vec::new();
    let low = page.since.map_or(MIN_SECONDS, |ms| {
        ms.div_euclid(1000) + i64::from(ms.rem_euclid(1000) != 0)
    });
    let high = page.after_ms.map_or(MAX_SECONDS, |ms| ms.div_euclid(1000));
    let bounds = format!(
        "{source} AND m.date_received <> 0
            AND (?5 IS NULL OR m.date_received * 1000 < ?5
                OR CAST(m.ROWID AS TEXT) > ?6 COLLATE BINARY)"
    );
    let newest = format!(
        "{bounds} AND m.date_received BETWEEN ?3 AND ?4
            ORDER BY m.date_received DESC LIMIT ?7"
    );
    if !page.resumes || page.after_ms.is_some() {
        reader
            .query(
                &newest,
                (
                    home,
                    target,
                    low.max(MIN_SECONDS),
                    high.min(MAX_SECONDS),
                    page.after_ms,
                    page.after_id,
                    page.fetch,
                ),
                |row| {
                    hits.push(dated_hit(row)?);
                    Ok(())
                },
            )
            .map_err(sql_error)?;
        if hits.len() == page.fetch as usize {
            let boundary = hits.last().and_then(|hit| hit.1).ok_or(FAILED)?;
            hits.retain(|hit| hit.1 != Some(boundary));
            // Apple indexes numeric timestamps, not the decimal text of
            // row IDs. Only the last timestamp can have a tie cut by LIMIT.
            // Seek back to it and take the right rows in public cursor order.
            let tied = format!(
                "{bounds} AND m.date_received = ?3
                ORDER BY CAST(m.ROWID AS TEXT) COLLATE BINARY LIMIT ?7"
            );
            reader
                .query(
                    &tied,
                    (
                        home,
                        target,
                        boundary / 1000,
                        0_i64,
                        page.after_ms,
                        page.after_id,
                        page.fetch - hits.len() as i64,
                    ),
                    |row| {
                        hits.push(dated_hit(row)?);
                        Ok(())
                    },
                )
                .map_err(sql_error)?;
        }
    }
    if page.since.is_none() && hits.len() < page.fetch as usize {
        // Undated rows come last. Seek the four invalid timestamp ranges
        // separately so this tail need not walk all the ordinary dates.
        let invalid = [
            "IS NULL".into(),
            "= 0".into(),
            format!("< {MIN_SECONDS}"),
            format!("> {MAX_SECONDS}"),
        ];
        let ranges = invalid.map(|range| format!("{source} AND m.date_received {range}"));
        let undated = format!(
            "SELECT message_id, CAST(message_id AS TEXT) AS sort_id FROM ({})
            WHERE (?3 IS NULL OR CAST(message_id AS TEXT) > ?3 COLLATE BINARY)
            ORDER BY sort_id COLLATE BINARY LIMIT ?4",
            ranges.join(" UNION ALL ")
        );
        let after = if page.resumes && page.after_ms.is_none() {
            page.after_id
        } else {
            None
        };
        reader
            .query(
                &undated,
                (home, target, after, page.fetch - hits.len() as i64),
                |row| {
                    hits.push((row.get(0)?, None));
                    Ok(())
                },
            )
            .map_err(sql_error)?;
    }
    Ok(hits)
}

fn dated_hit(row: &super::SqliteRow<'_>) -> SqliteResult<Hit> {
    let seconds: i64 = row.get(1)?;
    Ok((row.get(0)?, manifest::mail_date_ms(seconds)))
}
