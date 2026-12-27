//! Bounded, persistent history. The live MQTT connection is deliberately kept
//! outside SQLite: a saved sample or command can never authorize dispatch.
use super::models::*;
use chrono::{DateTime, Utc};
use rusqlite::{params, types::Type, Connection, OptionalExtension, Result, Row};
use serde::{de::DeserializeOwned, Serialize};
use std::path::Path;

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA synchronous=FULL;
PRAGMA busy_timeout=250;
CREATE TABLE IF NOT EXISTS panel_latest(
    device TEXT PRIMARY KEY, received_at INTEGER NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS panel_sample_latest(
    device TEXT PRIMARY KEY, received_at INTEGER NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS panel_history(
    id INTEGER PRIMARY KEY AUTOINCREMENT, device TEXT NOT NULL,
    received_at INTEGER NOT NULL, body TEXT NOT NULL,
    sampled_at INTEGER, origin INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS panel_history_device ON panel_history(device,id);
CREATE INDEX IF NOT EXISTS panel_history_age ON panel_history(received_at);
CREATE TABLE IF NOT EXISTS panel_metrics(
    device TEXT PRIMARY KEY, received_at INTEGER NOT NULL, body TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS panel_events(
    id INTEGER PRIMARY KEY AUTOINCREMENT, device TEXT NOT NULL,
    received_at INTEGER NOT NULL, gateway_boot INTEGER NOT NULL, event_id INTEGER,
    source TEXT NOT NULL, level TEXT NOT NULL, kind TEXT NOT NULL,
    command_id TEXT, direction TEXT NOT NULL, body TEXT NOT NULL,
    UNIQUE(device,gateway_boot,event_id)
);
CREATE INDEX IF NOT EXISTS panel_events_device ON panel_events(device,id);
CREATE INDEX IF NOT EXISTS panel_events_command ON panel_events(device,command_id,id);
CREATE INDEX IF NOT EXISTS panel_events_age ON panel_events(received_at);
CREATE INDEX IF NOT EXISTS panel_events_alert ON panel_events(device,kind,received_at);
CREATE TABLE IF NOT EXISTS panel_commands(
    id INTEGER PRIMARY KEY AUTOINCREMENT, device TEXT NOT NULL,
    command_id TEXT NOT NULL UNIQUE, status TEXT NOT NULL, issued_at INTEGER NOT NULL,
    body TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS panel_commands_device ON panel_commands(device,id);
CREATE INDEX IF NOT EXISTS panel_commands_pending ON panel_commands(device,issued_at)
    WHERE status IN ('PENDING','SENT');
CREATE INDEX IF NOT EXISTS panel_commands_age ON panel_commands(issued_at);
CREATE TABLE IF NOT EXISTS panel_gateway_boots(
    device TEXT NOT NULL, boot INTEGER NOT NULL, created_at INTEGER NOT NULL,
    PRIMARY KEY(device,boot)
);
CREATE TABLE IF NOT EXISTS panel_minute_history(
    id INTEGER PRIMARY KEY AUTOINCREMENT, device TEXT NOT NULL, bucket_start INTEGER NOT NULL,
    gateway_boot INTEGER NOT NULL, panel_boot INTEGER NOT NULL, session INTEGER NOT NULL,
    body TEXT NOT NULL,
    UNIQUE(device,bucket_start,gateway_boot,panel_boot,session)
);
CREATE INDEX IF NOT EXISTS panel_minute_device ON panel_minute_history(device,id);
CREATE INDEX IF NOT EXISTS panel_minute_order ON panel_minute_history(device,bucket_start,id);
CREATE INDEX IF NOT EXISTS panel_minute_age ON panel_minute_history(bucket_start);";

pub struct Store {
    pub conn: Connection,
}

pub struct Timed<T> {
    pub at: DateTime<Utc>,
    pub value: T,
}

#[repr(i64)]
enum Origin {
    Report = 0,
    Backfill = 1,
    TransportGap = 2,
}

/// A cursor is a row ID, but late inserts can be older than earlier IDs.
/// An expired or foreign cursor terminates pagination instead of looping.
fn cursor_fallback(query: &PageQuery) -> i64 {
    if query.before.is_none() {
        i64::MAX
    } else {
        i64::MIN
    }
}

fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

fn body<T: DeserializeOwned>(row: &Row<'_>, col: usize) -> Result<T> {
    let value: String = row.get(col)?;
    serde_json::from_str(&value)
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(col, Type::Text, Box::new(e)))
}

fn date(row: &Row<'_>, col: usize) -> Result<DateTime<Utc>> {
    let ms: i64 = row.get(col)?;
    DateTime::from_timestamp_millis(ms).ok_or(rusqlite::Error::IntegralValueOutOfRange(col, ms))
}

fn timed<T: DeserializeOwned>(row: &Row<'_>) -> Result<Timed<T>> {
    Ok(Timed {
        at: date(row, 0)?,
        value: body(row, 1)?,
    })
}

fn command(row: &Row<'_>) -> Result<PanelCommand> {
    let mut cmd: PanelCommand = body(row, 1)?;
    cmd.id = row.get(0)?;
    Ok(cmd)
}

fn page<T>(mut items: Vec<T>, limit: usize, id: impl Fn(&T) -> i64) -> Page<T> {
    let next_before = if items.len() > limit {
        items.truncate(limit);
        items.last().map(id)
    } else {
        None
    };
    Page { items, next_before }
}

impl Store {
    pub fn open(path: Option<&Path>) -> Result<Self> {
        let mut conn = match path {
            Some(path) => Connection::open(path)?,
            None => Connection::open_in_memory()?,
        };
        conn.execute_batch(SCHEMA)?;
        // Preserve IDs and timestamps of pre-upgrade observations.
        let tx = conn.transaction()?;
        let migrated: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('panel_history') WHERE name='sampled_at')",
            [], |r| r.get(0),
        )?;
        if !migrated {
            tx.execute_batch(
                "ALTER TABLE panel_history ADD COLUMN sampled_at INTEGER;
                 ALTER TABLE panel_history ADD COLUMN origin INTEGER NOT NULL DEFAULT 0;",
            )?;
        }
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS panel_history_order ON panel_history(
                device,COALESCE(sampled_at,received_at),id);
             CREATE INDEX IF NOT EXISTS panel_history_sample ON panel_history(
                device,json_extract(body,'$.gatewayBoot'),json_extract(body,'$.panelBoot'),
                json_extract(body,'$.session'),json_extract(body,'$.sample.tickMs'));",
        )?;
        tx.commit()?;
        Ok(Self { conn })
    }

    pub fn known_devices(&self) -> Result<Vec<(String, DateTime<Utc>, u32)>> {
        let mut stmt = self
            .conn
            .prepare_cached("SELECT device,received_at,body FROM panel_latest ORDER BY device")?;
        let rows = stmt
            .query_map([], |row| {
                let t: Telemetry = body(row, 2)?;
                Ok((row.get(0)?, date(row, 1)?, t.identity.gateway_boot))
            })?
            .collect::<Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// A normal UART reconnect or a stale detection already adds a gap.
    /// On server restart append one only where the last history point was
    /// still online (for example, after a server crash).
    pub fn restart_gaps(&mut self, now: DateTime<Utc>) -> Result<()> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT body FROM panel_history WHERE id IN (
                 SELECT MAX(id) FROM panel_history WHERE origin!=1 GROUP BY device
             )",
        )?;
        let points = stmt
            .query_map([], |row| body::<Telemetry>(row, 0))?
            .collect::<Result<Vec<_>>>()?;
        drop(stmt);
        for point in points.iter().filter(|p| p.online) {
            self.gap(point, now)?;
        }
        Ok(())
    }

    pub fn latest(&self, device: &str) -> Result<Option<Timed<Telemetry>>> {
        self.conn
            .query_row(
                "SELECT received_at,body FROM panel_latest WHERE device=?1",
                [device],
                timed,
            )
            .optional()
    }

    pub fn latest_sample(&self, device: &str) -> Result<Option<Timed<Telemetry>>> {
        self.conn
            .query_row(
                "SELECT received_at,body FROM panel_sample_latest WHERE device=?1",
                [device],
                timed,
            )
            .optional()
    }

    pub fn latest_metrics(&self, device: &str) -> Result<Option<Timed<LinkMetrics>>> {
        self.conn
            .query_row(
                "SELECT received_at,body FROM panel_metrics WHERE device=?1",
                [device],
                timed,
            )
            .optional()
    }

    pub fn save_telemetry(&mut self, t: &Telemetry, now: DateTime<Utc>, fresh: bool) -> Result<()> {
        // Duplicate raw gateway observations remain in the short history,
        // but repeated reads of one fresh panel tick are counted only once.
        let distinct_sample = if fresh {
            !self.latest_sample(&t.device_id)?.is_some_and(|last| {
                last.value.identity == t.identity
                    && last
                        .value
                        .sample_age_ms
                        .is_some_and(|age| age <= super::FRESH_MS)
                    && last
                        .value
                        .sample
                        .as_ref()
                        .zip(t.sample.as_ref())
                        .is_some_and(|(old, new)| old.tick_ms == new.tick_ms)
            })
        } else {
            false
        };
        let tx = self.conn.transaction()?;
        let value = encode(t)?;
        let p = params![t.device_id, now.timestamp_millis(), value];
        tx.execute(
            "INSERT INTO panel_latest VALUES (?1,?2,?3)
             ON CONFLICT(device) DO UPDATE SET received_at=excluded.received_at,body=excluded.body",
            p,
        )?;
        if t.sample.is_some() {
            tx.execute(
                "INSERT INTO panel_sample_latest VALUES (?1,?2,?3)
                 ON CONFLICT(device) DO UPDATE SET received_at=excluded.received_at,body=excluded.body",
                params![t.device_id, now.timestamp_millis(), value],
            )?;
        }
        tx.execute(
            "INSERT INTO panel_gateway_boots VALUES (?1,?2,?3)
             ON CONFLICT(device,boot) DO UPDATE SET created_at=excluded.created_at",
            params![t.device_id, t.identity.gateway_boot, now.timestamp_millis()],
        )?;
        let mut history = t.clone();
        if !fresh {
            history.online = false;
            history.sample = None;
            history.sample_age_ms = None;
        }
        let sampled = if fresh && t.store_ack {
            now - chrono::TimeDelta::milliseconds(i64::from(t.sample_age_ms.unwrap_or(0)))
        } else {
            now
        };
        Self::write_history(&tx, &history, sampled, now, Origin::Report)?;
        if !fresh || distinct_sample {
            Self::write_minute(&tx, &history, sampled)?;
        }
        tx.commit()
    }

    pub fn save_replay(
        &mut self,
        t: &Telemetry,
        sampled: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let tx = self.conn.transaction()?;
        let id = t.identity;
        let tick = t.sample.as_ref().expect("validated history point").tick_ms;
        let duplicate: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM panel_history
             WHERE device=?1 AND json_extract(body,'$.gatewayBoot')=?2
             AND json_extract(body,'$.panelBoot')=?3 AND json_extract(body,'$.session')=?4
             AND json_extract(body,'$.sample.tickMs')=?5)",
            params![
                t.device_id,
                id.gateway_boot,
                id.panel_boot,
                id.session,
                tick
            ],
            |row| row.get(0),
        )?;
        if !duplicate {
            let sampled = Self::replay_time(&tx, t, tick, sampled)?;
            Self::write_history(&tx, t, sampled, now, Origin::Backfill)?;
            Self::write_minute(&tx, t, sampled)?;
        }
        tx.commit()?;
        Ok(!duplicate)
    }

    /// Use the nearest live observations on either side as fixed clock
    /// anchors. Later packets should not shift an entire outage each time a
    /// fresh report arrives. In particular two QEMU guests (and real clocks)
    /// can advance at different rates. Never interpolate sensor *values*.
    fn replay_time(
        tx: &Connection,
        t: &Telemetry,
        tick: u32,
        fallback: DateTime<Utc>,
    ) -> Result<DateTime<Utc>> {
        let mut stmt = tx.prepare_cached(
            "SELECT COALESCE(sampled_at,received_at),body
             FROM panel_history WHERE device=?1 AND origin=0 ORDER BY id DESC LIMIT 1200",
        )?;
        let mut rows = stmt.query([&t.device_id])?;
        let mut later = None;
        while let Some(row) = rows.next()? {
            let stamp: i64 = row.get(0)?;
            let live: Telemetry = body(row, 1)?;
            if live.identity != t.identity {
                break;
            }
            let Some(sample) = live.sample else { continue };
            let distance = sample.tick_ms.wrapping_sub(tick) as i32;
            if distance > 0 {
                later = Some((stamp, i64::from(distance)));
                continue;
            }
            let Some((end, remaining)) = later else {
                return Ok(fallback);
            };
            let elapsed = -i64::from(distance);
            let span = end - stamp;
            if (1..=3_600_000).contains(&span) && elapsed + remaining <= 3_600_000 {
                let offset = span * elapsed / (elapsed + remaining);
                return Ok(DateTime::from_timestamp_millis(stamp + offset).unwrap_or(fallback));
            }
            break;
        }
        // At first provisioning there may be no preceding live report.
        Ok(later
            .and_then(|(end, ms)| DateTime::from_timestamp_millis(end - ms))
            .unwrap_or(fallback))
    }

    fn write_history(
        conn: &Connection,
        t: &Telemetry,
        sampled: DateTime<Utc>,
        now: DateTime<Utc>,
        origin: Origin,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO panel_history(device,received_at,body,sampled_at,origin) VALUES (?1,?2,?3,?4,?5)",
            params![t.device_id, now.timestamp_millis(), encode(t)?, sampled.timestamp_millis(), origin as i64],
        )?;
        Ok(())
    }

    pub fn gap(&mut self, last: &Telemetry, now: DateTime<Utc>) -> Result<()> {
        let mut t = last.clone();
        t.online = false;
        t.sample = None;
        t.sample_age_ms = None;
        let tx = self.conn.transaction()?;
        Self::write_history(&tx, &t, now, now, Origin::TransportGap)?;
        Self::write_minute(&tx, &t, now)?;
        tx.commit()
    }

    fn write_minute(conn: &Connection, t: &Telemetry, now: DateTime<Utc>) -> Result<()> {
        let bucket = MinutePoint::bucket(now);
        let id = t.identity;
        let existing=conn.prepare_cached(
            "SELECT id,body FROM panel_minute_history
             WHERE device=?1 AND bucket_start=?2 AND gateway_boot=?3 AND panel_boot=?4 AND session=?5"
        )?.query_row(params![t.device_id,bucket,id.gateway_boot,id.panel_boot,id.session], |row| {
            let mut point:MinutePoint=body(row,1)?;
            point.id=row.get(0)?;
            Ok(point)
        }).optional()?;
        let mut point = existing.unwrap_or_else(|| MinutePoint::new(id, now));
        point.record(t.sample.as_ref(), now);
        if point.id != 0 {
            conn.execute(
                "UPDATE panel_minute_history SET body=?1 WHERE id=?2",
                params![encode(&point)?, point.id],
            )?;
        } else {
            conn.execute(
                "INSERT INTO panel_minute_history(device,bucket_start,gateway_boot,panel_boot,session,body)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![t.device_id,bucket,id.gateway_boot,id.panel_boot,id.session,encode(&point)?],
            )?;
        }
        Ok(())
    }

    pub fn minute_history(&self, device: &str, query: &PageQuery) -> Result<Page<MinutePoint>> {
        let limit = query.limit(120);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,body FROM panel_minute_history WHERE device=?1
             AND (bucket_start,id) < (COALESCE((SELECT bucket_start FROM panel_minute_history
                  WHERE device=?1 AND id=?2),?4),?2)
             ORDER BY bucket_start DESC,id DESC LIMIT ?3",
        )?;
        let items = stmt
            .query_map(
                params![
                    device,
                    query.before(),
                    (limit + 1) as i64,
                    cursor_fallback(query)
                ],
                |row| {
                    let mut point: MinutePoint = body(row, 1)?;
                    point.id = row.get(0)?;
                    Ok(point)
                },
            )?
            .collect::<Result<Vec<_>>>()?;
        Ok(page(items, limit, |point| point.id))
    }

    pub fn history(&self, device: &str, query: &PageQuery) -> Result<Page<HistoryPoint>> {
        let limit = query.limit(120);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,received_at,body,COALESCE(sampled_at,received_at),origin FROM panel_history
             WHERE device=?1 AND (COALESCE(sampled_at,received_at),id) <
                 (COALESCE((SELECT COALESCE(sampled_at,received_at) FROM panel_history
                  WHERE device=?1 AND id=?2),?4),?2)
             ORDER BY COALESCE(sampled_at,received_at) DESC,id DESC LIMIT ?3",
        )?;
        let items = stmt
            .query_map(
                params![
                    device,
                    query.before(),
                    (limit + 1) as i64,
                    cursor_fallback(query)
                ],
                |row| {
                    let t: Telemetry = body(row, 2)?;
                    let origin: i64 = row.get(4)?;
                    Ok(HistoryPoint {
                        id: row.get(0)?,
                        received_at: date(row, 1)?,
                        sampled_at: date(row, 3)?,
                        backfilled: origin == Origin::Backfill as i64,
                        transport_gap: origin == Origin::TransportGap as i64,
                        identity: t.identity,
                        gateway_tick: t.gateway_tick,
                        online: t.online,
                        sample: t.sample,
                    })
                },
            )?
            .collect::<Result<Vec<_>>>()?;
        Ok(page(items, limit, |i| i.id))
    }

    pub fn save_metrics(&self, m: &LinkMetrics, now: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO panel_metrics VALUES (?1,?2,?3)
             ON CONFLICT(device) DO UPDATE SET received_at=excluded.received_at,body=excluded.body",
            params![m.device_id, now.timestamp_millis(), encode(m)?],
        )?;
        Ok(())
    }

    pub fn save_event(&self, event: &LinkEvent, now: DateTime<Utc>) -> Result<bool> {
        Self::write_event(&self.conn, event, now)
    }

    fn write_event(conn: &Connection, event: &LinkEvent, now: DateTime<Utc>) -> Result<bool> {
        Ok(conn.execute(
            "INSERT INTO panel_events(device,received_at,gateway_boot,event_id,source,level,kind,
                 command_id,direction,body)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
             ON CONFLICT(device,gateway_boot,event_id) DO NOTHING",
            params![
                event.device_id,
                now.timestamp_millis(),
                event.identity.gateway_boot,
                event.event_id,
                event.source,
                event.level,
                event.kind,
                event.command_id,
                event.direction,
                encode(event)?
            ],
        )? != 0)
    }

    pub fn events(&self, device: &str, query: &EventQuery) -> Result<Page<LinkEventRecord>> {
        let limit = query.page().limit(100);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,received_at,body FROM panel_events
             WHERE device=?1 AND id<?2
             AND (?3 IS NULL OR source=?3) AND (?4 IS NULL OR level=?4)
             AND (?5 IS NULL OR kind=?5) AND (?6 IS NULL OR command_id=?6)
             AND (?7 IS NULL OR direction=?7)
             ORDER BY id DESC LIMIT ?8",
        )?;
        let items = stmt
            .query_map(
                params![
                    device,
                    query.page().before(),
                    query.source,
                    query.level,
                    query.kind,
                    query.command_id,
                    query.direction,
                    (limit + 1) as i64
                ],
                |row| {
                    Ok(LinkEventRecord {
                        id: row.get(0)?,
                        received_at: date(row, 1)?,
                        event: body(row, 2)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>>>()?;
        Ok(page(items, limit, |i| i.id))
    }

    pub fn recent_crc_burst(&self, device: &str, boot: u32, cutoff: i64) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM panel_events WHERE device=?1 AND gateway_boot=?2
                AND kind='CRC' AND received_at>=?3 AND source IN ('gateway','panel')
                GROUP BY source HAVING COUNT(*)>=3)",
            params![device, boot, cutoff],
            |row| row.get(0),
        )
    }

    pub fn unknown_command_streak(&self, device: &str) -> Result<bool> {
        self.conn.query_row(
            "SELECT COUNT(*)=3 AND COALESCE(SUM(status='UNKNOWN'),0)=3 FROM (
                 SELECT status FROM panel_commands WHERE device=?1 ORDER BY id DESC LIMIT 3
             )",
            [device],
            |row| row.get(0),
        )
    }

    pub fn latest_command(&self, device: &str) -> Result<Option<PanelCommand>> {
        self.conn
            .query_row(
                "SELECT id,body FROM panel_commands WHERE device=?1 ORDER BY id DESC LIMIT 1",
                [device],
                command,
            )
            .optional()
    }

    pub fn command(&self, device: &str, id: &str) -> Result<Option<PanelCommand>> {
        self.conn
            .query_row(
                "SELECT id,body FROM panel_commands WHERE device=?1 AND command_id=?2",
                params![device, id],
                command,
            )
            .optional()
    }

    pub fn pending(&self, device: &str) -> Result<Vec<PanelCommand>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,body FROM panel_commands WHERE device=?1 AND status IN ('PENDING','SENT')",
        )?;
        let rows = stmt
            .query_map([device], command)?
            .collect::<Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn expired(&self, cutoff: i64) -> Result<Vec<PanelCommand>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,body FROM panel_commands WHERE status IN ('PENDING','SENT') AND issued_at<=?1",
        )?;
        let rows = stmt
            .query_map([cutoff], command)?
            .collect::<Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn create_command(&mut self, cmd: &mut PanelCommand, event: &LinkEvent) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO panel_commands(device,command_id,status,issued_at,body) VALUES(?1,?2,?3,?4,?5)",
            params![cmd.device_id,cmd.command_id,cmd.status.as_str(),cmd.issued_at.timestamp_millis(),
                encode(cmd)?],
        )?;
        cmd.id = tx.last_insert_rowid();
        Self::write_event(&tx, event, cmd.updated_at)?;
        tx.commit()
    }

    pub fn update_command(&mut self, cmd: &PanelCommand, event: &LinkEvent) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "UPDATE panel_commands SET status=?1,body=?2 WHERE id=?3",
            params![cmd.status.as_str(), encode(cmd)?, cmd.id],
        )?;
        Self::write_event(&tx, event, cmd.updated_at)?;
        tx.commit()
    }

    pub fn commands(&self, device: &str, query: &PageQuery) -> Result<Page<PanelCommand>> {
        let limit = query.limit(100);
        let mut stmt = self.conn.prepare_cached(
            "SELECT id,body FROM panel_commands WHERE device=?1 AND id<?2 ORDER BY id DESC LIMIT ?3",
        )?;
        let items = stmt
            .query_map(params![device, query.before(), (limit + 1) as i64], command)?
            .collect::<Result<Vec<_>>>()?;
        Ok(page(items, limit, |i| i.id))
    }

    pub fn seen_gateway(&self, device: &str, boot: u32) -> Result<bool> {
        self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM panel_gateway_boots WHERE device=?1 AND boot=?2)",
            params![device, boot],
            |row| row.get(0),
        )
    }

    pub fn prune(&mut self, now: DateTime<Utc>) -> Result<()> {
        const DAY_MS: i64 = 86_400_000;
        let ms = now.timestamp_millis();
        let tx = self.conn.transaction()?;
        // Time windows plus hard global row limits bound bursty input. Latest
        // state is separate and survives history expiry. SQLite reuses freed pages.
        tx.execute(
            "DELETE FROM panel_history WHERE received_at<?1",
            [ms - DAY_MS],
        )?;
        tx.execute(
            "DELETE FROM panel_events WHERE received_at<?1",
            [ms - 7 * DAY_MS],
        )?;
        tx.execute(
            "DELETE FROM panel_commands WHERE issued_at<?1 AND status NOT IN ('PENDING','SENT')",
            [ms - 30 * DAY_MS],
        )?;
        tx.execute("DELETE FROM panel_history WHERE id <= COALESCE((SELECT id FROM panel_history ORDER BY id DESC LIMIT 1 OFFSET 499999),0)-1",[])?;
        tx.execute("DELETE FROM panel_events WHERE id <= COALESCE((SELECT id FROM panel_events ORDER BY id DESC LIMIT 1 OFFSET 99999),0)-1",[])?;
        tx.execute("DELETE FROM panel_commands WHERE status NOT IN ('PENDING','SENT') AND id <= COALESCE((SELECT id FROM panel_commands ORDER BY id DESC LIMIT 1 OFFSET 49999),0)-1",[])?;
        tx.execute(
            "DELETE FROM panel_gateway_boots WHERE created_at<?1",
            [ms - 30 * DAY_MS],
        )?;
        tx.execute(
            "DELETE FROM panel_minute_history WHERE bucket_start<?1",
            [MinutePoint::bucket(now) - 30 * DAY_MS],
        )?;
        tx.execute("DELETE FROM panel_minute_history WHERE
            id <= COALESCE((SELECT id FROM panel_minute_history ORDER BY id DESC LIMIT 1 OFFSET 499999),0)-1",
            [])?;

        tx.commit()
    }
}
