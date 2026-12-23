const SHORT_DATE_FMT = new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric' });
const EXACT_TIME_FMT = new Intl.DateTimeFormat(undefined, { hour: 'numeric', minute: '2-digit' });
const EXACT_DATE_FMT = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' });

const MAX_CACHE_ENTRIES = 512;
const shortDateCache = new Map<number, string>();
const exactTimeCache = new Map<number, string>();
const exactDateCache = new Map<number, string>();
const localDayKeyCache = new Map<number, number>();

function cacheSet<K, V>(map: Map<K, V>, key: K, value: V): V {
  if (map.size >= MAX_CACHE_ENTRIES) {
    map.clear();
  }
  map.set(key, value);
  return value;
}

function localDayKeyForMinute(minuteBucket: number, ms: number): number {
  const cached = localDayKeyCache.get(minuteBucket);
  if (cached !== undefined) return cached;
  const d = new Date(ms);
  const key = d.getFullYear() * 10000 + (d.getMonth() + 1) * 100 + d.getDate();
  return cacheSet(localDayKeyCache, minuteBucket, key);
}

export function formatRelativeAgeShort(ms: number, nowMs: number): string {
  if (!Number.isFinite(ms) || !Number.isFinite(nowMs)) return '';
  const diffSec = Math.max(0, Math.floor((nowMs - ms) / 1000));
  if (diffSec < 45) return 'just now';
  const diffMin = Math.floor(diffSec / 60);
  if (diffMin < 60) return `${diffMin}m ago`;
  const diffHr = Math.floor(diffMin / 60);
  if (diffHr < 24) return `${diffHr}h ago`;
  const diffDay = Math.floor(diffHr / 24);
  if (diffDay < 7) return `${diffDay}d ago`;
  const dayBucket = Math.floor(ms / 86_400_000);
  const cached = shortDateCache.get(dayBucket);
  if (cached !== undefined) return cached;
  return cacheSet(shortDateCache, dayBucket, SHORT_DATE_FMT.format(new Date(ms)));
}

export function formatExactClock(ms: number, nowMs: number): string {
  if (!Number.isFinite(ms) || !Number.isFinite(nowMs)) return '';
  const minBucket = Math.floor(ms / 60_000);
  const nowMinBucket = Math.floor(nowMs / 60_000);
  const msgDay = localDayKeyForMinute(minBucket, ms);
  const nowDay = localDayKeyForMinute(nowMinBucket, nowMs);

  let timeStr = exactTimeCache.get(minBucket);
  if (timeStr === undefined) {
    timeStr = cacheSet(exactTimeCache, minBucket, EXACT_TIME_FMT.format(new Date(ms)));
  }
  if (msgDay === nowDay) return timeStr;

  let dateStr = exactDateCache.get(msgDay);
  if (dateStr === undefined) {
    dateStr = cacheSet(exactDateCache, msgDay, EXACT_DATE_FMT.format(new Date(ms)));
  }
  return `${dateStr}, ${timeStr}`;
}

export function formatCompactDuration(secs: number): string {
  if (!Number.isFinite(secs) || secs <= 0) return '';
  if (secs < 60) return `${secs < 10 ? secs.toFixed(1) : Math.round(secs)}s`;
  const mins = Math.floor(secs / 60);
  const rem = Math.round(secs % 60);
  if (mins < 60) return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  const hrs = Math.floor(mins / 60);
  const remMin = mins % 60;
  return remMin > 0 ? `${hrs}h ${remMin}m` : `${hrs}h`;
}
