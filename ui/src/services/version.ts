export const APP_VERSION: string =
  typeof __AE_APP_VERSION__ !== 'undefined' ? __AE_APP_VERSION__ : '0.1.0';

export const APP_CHANGELOG_NOTES: string | null =
  typeof __AE_APP_CHANGELOG__ !== 'undefined' && __AE_APP_CHANGELOG__.trim()
    ? __AE_APP_CHANGELOG__.trim()
    : null;

export const APP_GIT_SHA: string =
  typeof __AE_GIT_SHA__ !== 'undefined' ? __AE_GIT_SHA__ : 'unknown';

export const APP_BUILD_TIME: string =
  typeof __AE_BUILD_TIME__ !== 'undefined' ? __AE_BUILD_TIME__ : '';

export function formatShortVersion(v?: string | null): string {
  if (!v) return 'v0.0.0';
  return v.startsWith('v') ? v : `v${v}`;
}

export function compareSemVer(a: string, b: string): number {
  const parse = (raw: string) => {
    const clean = raw.trim().replace(/^[vV]/, '').split('+')[0] ?? '';
    const [core, pre] = clean.split('-', 2);
    const nums = (core ?? '').split('.').map((n) => Number.parseInt(n, 10) || 0);
    return {
      major: nums[0] ?? 0,
      minor: nums[1] ?? 0,
      patch: nums[2] ?? 0,
      pre: pre || null,
    };
  };
  const va = parse(a);
  const vb = parse(b);
  if (va.major !== vb.major) return va.major - vb.major;
  if (va.minor !== vb.minor) return va.minor - vb.minor;
  if (va.patch !== vb.patch) return va.patch - vb.patch;
  if (!va.pre && !vb.pre) return 0;
  if (!va.pre) return 1;
  if (!vb.pre) return -1;
  return va.pre.localeCompare(vb.pre, undefined, { numeric: true });
}
