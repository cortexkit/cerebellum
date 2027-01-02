//! Apple Mail keeps Gmail messages in a home mailbox (often All Mail),
//! with Inbox and other label memberships in a separate relation.

use std::collections::BTreeSet;

use cerebellum_ability::mailboxes::{account_id, covering_account};
use cerebellum_macos::ability_store::{SqliteReader, SqliteResult};

use super::{borrowed_text, manifest, row_limit, sql_error, Result, FAILED, MAX_LISTED_ROWS};

const LABELS_BY_MAILBOX: &str = "SELECT l.message_id FROM main.labels l WHERE l.mailbox_id = ?1";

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

fn home_mailboxes(reader: &SqliteReader, mailbox: &str) -> Result<(i64, Vec<i64>)> {
    let account = account_id(mailbox);
    let mut target = None;
    let mut homes = Vec::new();
    let mut listed = 0;
    reader
        .query(manifest::MAIL_ACCOUNT_MAILBOXES, [row_limit()], |row| {
            listed += 1;
            if let Some(url) = borrowed_text(row, 1)? {
                if url == mailbox {
                    target = Some(row.get(0)?);
                } else if account.as_ref().is_some_and(|key| eligible_home(url, key)) {
                    homes.push(row.get(0)?);
                }
            }
            Ok(())
        })
        .map_err(sql_error)?;
    if listed > MAX_LISTED_ROWS {
        return Err(FAILED);
    }
    Ok((target.ok_or(FAILED)?, homes))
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
) -> Result<Option<Vec<i64>>> {
    if !manifest::has_mail_labels(reader).map_err(sql_error)? {
        return Ok(None);
    }
    let (target, homes) = home_mailboxes(reader, mailbox)?;
    if homes.is_empty() {
        return Ok(None);
    }

    let mut reverse = false;
    reader
        .query(
            &format!("EXPLAIN QUERY PLAN {LABELS_BY_MAILBOX}"),
            [target],
            |row| {
                reverse |= seeks(
                    borrowed_text(row, 3)?.unwrap_or_default(),
                    "l",
                    "mailbox_id=?",
                );
                Ok(())
            },
        )
        .map_err(sql_error)?;

    let mut hits = home_page(reader, target, target, page, false, true)?;
    // Keep SQL below the reader's statement-size limit even with thousands
    // of mailboxes. The message-leading plan needs no literal list of homes.
    if reverse && homes.len() <= 2_000 {
        reverse_page(reader, target, &homes, page, &mut hits)?;
        keep_page(&mut hits, page.fetch);
    } else {
        // The primary key starts with message_id. Seek each eligible home
        // instead of scanning the labels table for the requested mailbox.
        for (index, home) in homes.into_iter().enumerate() {
            let mut probe = *page;
            if hits.len() == page.fetch as usize {
                // A stream cannot displace the current last row with an
                // earlier timestamp, but it can still win a tie.
                probe.since = probe.since.max(hits.last().and_then(|hit| hit.1));
            }
            hits.extend(home_page(reader, home, target, &probe, true, index == 0)?);
            keep_page(&mut hits, page.fetch);
        }
    }
    Ok(Some(hits.into_iter().map(|(id, _)| id).collect()))
}

fn keep_page(hits: &mut Vec<Hit>, fetch: i64) {
    hits.sort_by_cached_key(|&(id, ms)| (std::cmp::Reverse(ms), id.to_string()));
    hits.truncate(fetch as usize);
}

fn reverse_page(
    reader: &SqliteReader,
    target: i64,
    homes: &[i64],
    page: &Page<'_>,
    hits: &mut Vec<Hit>,
) -> Result<()> {
    let sql = format!(
        "SELECT message_id, sort_ms FROM (
            SELECT DISTINCT m.ROWID AS message_id, CAST(m.ROWID AS TEXT) AS sort_id,
                CASE WHEN m.date_received BETWEEN {MIN_SECONDS} AND {MAX_SECONDS}
                     AND m.date_received <> 0 THEN m.date_received * 1000 END AS sort_ms
            FROM main.labels l CROSS JOIN main.messages m ON m.ROWID = l.message_id
            WHERE l.mailbox_id = ?1 AND m.mailbox IN ({})
              AND (m.deleted IS NULL OR m.deleted = 0))
        WHERE (?2 IS NULL OR sort_ms >= ?2)
          AND (?3 = 0 OR (?4 IS NOT NULL AND (sort_ms < ?4 OR sort_ms IS NULL
                 OR (sort_ms = ?4 AND sort_id > ?5 COLLATE BINARY)))
               OR (?4 IS NULL AND sort_ms IS NULL AND sort_id > ?5 COLLATE BINARY))
        ORDER BY sort_ms DESC, sort_id COLLATE BINARY LIMIT ?6",
        manifest::integer_list(homes)
    );
    reader
        .query(
            &sql,
            (
                target,
                page.since,
                page.resumes,
                page.after_ms,
                page.after_id,
                page.fetch,
            ),
            |row| {
                hits.push((row.get(0)?, row.get(1)?));
                Ok(())
            },
        )
        .map_err(sql_error)
}

fn home_page(
    reader: &SqliteReader,
    home: i64,
    target: i64,
    page: &Page<'_>,
    labelled: bool,
    check_plan: bool,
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
    if check_plan {
        check_home_seek(reader, &newest, labelled)?;
    }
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

fn check_home_seek(reader: &SqliteReader, sql: &str, labelled: bool) -> Result<()> {
    let mut home_seek = false;
    let mut label_seek = false;
    let mut sorts = false;
    reader
        .query(
            &format!("EXPLAIN QUERY PLAN {sql}"),
            (0_i64, 1_i64, 0_i64, 1_i64, None::<i64>, None::<&str>, 1_i64),
            |row| {
                let detail = borrowed_text(row, 3)?.unwrap_or_default();
                home_seek |= seeks(detail, "m", "mailbox=? AND date_received>");
                label_seek |= pair_seeks(detail);
                sorts |= detail.contains("TEMP B-TREE");
                Ok(())
            },
        )
        .map_err(sql_error)?;
    if !home_seek || (labelled && !label_seek) || sorts {
        return Err(FAILED);
    }
    Ok(())
}
