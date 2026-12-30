import test from 'node:test';
import assert from 'node:assert/strict';
import {
  formatDiskIoRate,
  formatLatencyMs,
  normalizeDiskList,
  summarizeMachineStallHealth,
} from '../src/utils/diskHealth.ts';

test('normalizeDiskList sorts DB disk first and falls back to legacy single disk', () => {
  const disks = normalizeDiskList({
    disks: [
      { mount_point: '/mnt/data', device: 'sda1', fs_type: 'ext4', used_gb: 794, total_gb: 916, io_util_pct: 94.2, read_mb_s: 12.4, write_mb_s: 31.8, is_db_disk: false },
      { mount_point: '/', device: 'dm-0', fs_type: 'ext4', used_gb: 65, total_gb: 107, io_util_pct: 1.2, read_mb_s: 0.2, write_mb_s: 0.8, is_db_disk: true },
    ],
  });
  assert.equal(disks.length, 2);
  assert.equal(disks[0].mountPoint, '/');
  assert.equal(disks[0].isDbDisk, true);
  assert.equal(disks[0].stalling, false);
  assert.equal(disks[1].mountPoint, '/mnt/data');
  assert.equal(disks[1].usedPct, 87);
  assert.equal(disks[1].stalling, true);

  const legacy = normalizeDiskList({ disk_used_gb: 24, disk_total_gb: 80 });
  assert.equal(legacy.length, 1);
  assert.equal(legacy[0].mountPoint, '/');
  assert.equal(legacy[0].usedPct, 30);
});

test('summarizeMachineStallHealth flags disk stalling, slow DB, and daemon lag', () => {
  assert.equal(
    summarizeMachineStallHealth({
      io_pressure_avg10_pct: 2.1,
      db_latency_ms: 14,
      event_loop_stall_ms: 8,
      disks: [{ mount_point: '/', used_gb: 50, total_gb: 100, io_util_pct: 5, is_db_disk: true }],
    }),
    null
  );

  const stall = summarizeMachineStallHealth({
    io_pressure_avg10_pct: 44.2,
    db_latency_ms: 1420,
    event_loop_stall_ms: 6100,
    disks: [
      { mount_point: '/', used_gb: 65, total_gb: 107, io_util_pct: 3, is_db_disk: true },
      { mount_point: '/mnt/data', used_gb: 842, total_gb: 916, io_util_pct: 98.4, is_db_disk: false },
    ],
  });
  assert.ok(stall);
  assert.equal(stall.tone, 'rose');
  assert.equal(stall.label, 'Disk stalling');
  assert.match(stall.detail, /I\/O pressure 44%/);
  assert.match(stall.detail, /\/mnt\/data 98% busy/);
  assert.match(stall.detail, /DB probe 1\.4s/);
  assert.match(stall.detail, /event-loop lag 6\.1s/);

  const warn = summarizeMachineStallHealth({
    db_latency_ms: 340,
  });
  assert.ok(warn);
  assert.equal(warn.tone, 'amber');
  assert.equal(warn.label, 'Slow DB I/O');
});

test('formatters produce clean zero-emoji strings', () => {
  assert.equal(formatDiskIoRate(0, 0.02), 'Idle');
  assert.equal(formatDiskIoRate(12.34, 4.56), 'R 12.3 · W 4.6 MB/s');
  assert.equal(formatLatencyMs(42), '42ms');
  assert.equal(formatLatencyMs(2450), '2.5s');
});
