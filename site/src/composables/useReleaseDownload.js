import { ref, onMounted } from "vue";

const REPO = "AlwaysOverScope/metrodeck";
const RELEASES_FALLBACK_PAGE = `https://github.com/${REPO}/releases/latest`;
const RELEASES_DOWNLOAD_PATH_RE = /^\/AlwaysOverScope\/metrodeck\/releases\/download\/[A-Za-z0-9._-]+\/[A-Za-z0-9._-]+$/;
const RELEASES_PAGE_PATH_RE = /^\/AlwaysOverScope\/metrodeck\/releases\/(?:latest|tag\/[A-Za-z0-9._-]+)$/;
const RELEASES_LIST_API = `https://api.github.com/repos/${REPO}/releases?per_page=100`;
const RELEASES_LATEST_API = `https://api.github.com/repos/${REPO}/releases/latest`;
const RELEASES_BY_TAG_API = (tag) =>
  `https://api.github.com/repos/${REPO}/releases/tags/${encodeURIComponent(tag)}`;

function hasUnsafeEncodedPath(pathname) {
  if (/\\|%2e|%2f|%5c/i.test(pathname)) return true;
  let decoded;
  try {
    decoded = decodeURIComponent(pathname);
  } catch {
    return true;
  }
  return decoded !== pathname || decoded.includes("..") || decoded.includes("\\");
}

export function isValidDownloadUrl(url) {
  if (typeof url !== "string" || !url.trim()) return false;
  if (url.includes("\\") || /%2e|%2f|%5c/i.test(url)) return false;
  try {
    const u = new URL(url);
    if (u.protocol !== "https:" || u.hostname !== "github.com") return false;
    if (u.username || u.password || u.port || u.search || u.hash) return false;
    if (hasUnsafeEncodedPath(u.pathname)) return false;
    return RELEASES_DOWNLOAD_PATH_RE.test(u.pathname);
  } catch {
    return false;
  }
}

export function isValidReleasePageUrl(url) {
  if (typeof url !== "string" || !url.trim()) return false;
  if (url.includes("\\") || /%2e|%2f|%5c/i.test(url)) return false;
  try {
    const u = new URL(url);
    if (u.protocol !== "https:" || u.hostname !== "github.com") return false;
    if (u.username || u.password || u.port || u.search || u.hash) return false;
    if (hasUnsafeEncodedPath(u.pathname)) return false;
    return RELEASES_PAGE_PATH_RE.test(u.pathname);
  } catch {
    return false;
  }
}

export function pickChecksumsUrl(assets) {
  if (!Array.isArray(assets)) return "";
  const sums = assets.find(
    (a) =>
      a &&
      a.name === "SHA256SUMS.txt" &&
      isValidDownloadUrl(a.browser_download_url)
  );
  return sums ? sums.browser_download_url : "";
}

export const isTrustedReleaseDownloadUrl = isValidDownloadUrl;
export const isTrustedReleasePageUrl = isValidReleasePageUrl;

let cachedReleasesPromise = null;

function fetchJson(url) {
  return fetch(url, {
    headers: { Accept: "application/vnd.github+json" },
  })
    .then((res) => (res.ok ? res.json() : null))
    .catch(() => null);
}

function fetchReleases() {
  if (!cachedReleasesPromise) {
    cachedReleasesPromise = (async () => {
      // 1. Always resolve the canonical latest core release (O(1), never truncated by GitHub's
      //    /releases pagination or lexicographic tag sorting across split v*/app-v*/tools-v*/site-v* tags).
      const latestCore = await fetchJson(RELEASES_LATEST_API);
      const validCore = latestCore && !latestCore.draft ? latestCore : null;

      // 2. Directly fetch the matching split app release tag (app-vX.Y.Z) when latest core is vX.Y.Z.
      let pairedApp = null;
      if (validCore?.tag_name && /^v\d/i.test(validCore.tag_name)) {
        const candidate = await fetchJson(RELEASES_BY_TAG_API(`app-${validCore.tag_name}`));
        if (candidate && !candidate.draft) {
          pairedApp = candidate;
        }
      }

      if (pairedApp && validCore) {
        return [pairedApp, validCore];
      }

      // 3. Fallback (e.g. core-only release without a matching app-vX.Y.Z): scan up to 100 releases.
      const list = await fetchJson(RELEASES_LIST_API);
      const collected = [];
      const seen = new Set();
      const push = (rel) => {
        if (!rel || rel.draft || !rel.tag_name || seen.has(rel.tag_name)) return;
        seen.add(rel.tag_name);
        collected.push(rel);
      };
      push(pairedApp);
      push(validCore);
      if (Array.isArray(list)) {
        for (const r of list) push(r);
      }
      return collected;
    })().catch(() => []);
  }
  return cachedReleasesPromise;
}

export function parseSemver(tag = "") {
  const m = String(tag).match(/v(\d+)\.(\d+)\.(\d+)(?:-([0-9A-Za-z.-]+))?/);
  if (!m) return null;
  return {
    major: Number(m[1]),
    minor: Number(m[2]),
    patch: Number(m[3]),
    prerelease: m[4] || "",
  };
}

export function compareReleaseDesc(a, b) {
  const sa = parseSemver(a?.tag_name);
  const sb = parseSemver(b?.tag_name);
  if (sa && sb) {
    if (sb.major !== sa.major) return sb.major - sa.major;
    if (sb.minor !== sa.minor) return sb.minor - sa.minor;
    if (sb.patch !== sa.patch) return sb.patch - sa.patch;
    if (!sa.prerelease && sb.prerelease) return -1;
    if (sa.prerelease && !sb.prerelease) return 1;
    if (sa.prerelease !== sb.prerelease) return sb.prerelease.localeCompare(sa.prerelease);
  } else if (sb && !sa) {
    return 1;
  } else if (sa && !sb) {
    return -1;
  }
  const ta = Date.parse(a?.published_at || a?.created_at || "") || 0;
  const tb = Date.parse(b?.published_at || b?.created_at || "") || 0;
  return tb - ta;
}

export function normalizeDisplayTag(tag = "") {
  const m = String(tag).match(/(v\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)/);
  return m ? m[1] : String(tag);
}

function hasDesktopInstaller(assets = []) {
  return assets.some((a) => {
    const n = (a?.name || "").toLowerCase();
    return (
      n.endsWith(".dmg") ||
      n.endsWith("-setup.exe") ||
      n.endsWith(".msi") ||
      n.endsWith(".appimage") ||
      n.endsWith(".deb") ||
      n.endsWith(".apk")
    );
  });
}

function pickLatestByPredicate(releases, pred) {
  const matching = releases.filter(pred);
  if (matching.length === 0) return null;
  const stable = matching.filter((r) => !r.prerelease);
  const pool = stable.length > 0 ? stable : matching;
  return [...pool].sort(compareReleaseDesc)[0];
}

export function detectPlatform(ua = "", platformHint = "") {
  const s = `${platformHint} ${ua}`;
  if (/Android/i.test(s)) return { os: "android", arch: "aarch64" };
  if (/iPhone|iPad|iPod/i.test(s)) return { os: "ios", arch: "aarch64" };
  if (/Win/i.test(s)) return { os: "win", arch: /arm64|aarch64/i.test(s) ? "aarch64" : "x86_64" };
  if (/Mac/i.test(s)) return { os: "mac", arch: /intel|x86_64|x64/i.test(s) ? "x86_64" : "aarch64" };
  if (/Linux|X11/i.test(s)) {
    return { os: "linux", arch: /aarch64|arm64/i.test(s) ? "aarch64" : "x86_64" };
  }
  return { os: "unknown", arch: "x86_64" };
}

export function pickInstallerAsset(assets, { os, arch }) {
  if (!Array.isArray(assets) || assets.length === 0) return null;
  const valid = assets.filter(
    (a) =>
      a &&
      typeof a.name === "string" &&
      isTrustedReleaseDownloadUrl(a.browser_download_url) &&
      !a.name.endsWith(".sha256") &&
      a.name !== "SHA256SUMS.txt"
  );
  const find = (pred) => valid.find((a) => pred(a.name.toLowerCase()));

  if (os === "mac") {
    return (
      find((n) => n.endsWith(".dmg") && (n.includes("aarch64") || n.includes("arm64") || n.includes("universal"))) ||
      find((n) => n.endsWith(".dmg")) ||
      find((n) => n.includes("darwin") && n.includes("metrodeck-daemon")) ||
      find((n) => n.includes("darwin") && !n.includes("tools")) ||
      null
    );
  }

  if (os === "win") {
    return (
      find((n) => n.endsWith(".exe") && n.includes("setup")) ||
      find((n) => n.endsWith(".msi")) ||
      find(
        (n) =>
          n.endsWith(".exe") &&
          !n.startsWith("metrodeck-daemon-") &&
          !n.startsWith("metrodeck-windows-") &&
          !n.startsWith("mdt")
      ) ||
      find((n) => n === "metrodeck-windows-x86_64.exe") ||
      find((n) => n.endsWith(".exe") && n.includes("windows")) ||
      null
    );
  }

  if (os === "linux") {
    return (
      find((n) => n.endsWith(".appimage")) ||
      find((n) => n.endsWith(".deb")) ||
      find((n) => n === `metrodeck-linux-${arch}`) ||
      find((n) => n === "metrodeck-linux-x86_64") ||
      find((n) => n.includes("linux") && n.includes("metrodeck-daemon")) ||
      null
    );
  }

  if (os === "android") {
    return find((n) => n.endsWith(".apk")) || null;
  }

  return null;
}

const LABELS = {
  mac: "Download for macOS",
  win: "Download for Windows",
  linux: "Download for Linux",
  android: "Download for Android",
  ios: "View Releases",
  unknown: "Download MetroDeck",
};

export function useReleaseDownload() {
  // SSR-safe initial values (hydrated cleanly on client mount)
  const os = ref("unknown");
  const label = ref("Download MetroDeck");
  const href = ref(RELEASES_FALLBACK_PAGE);
  const releasesPage = ref(RELEASES_FALLBACK_PAGE);
  const checksumsUrl = ref("");
  const assetName = ref("");
  const releaseTag = ref("");
  const rawTag = ref("");
  const isDirectDownload = ref(false);

  onMounted(async () => {
    const detected = detectPlatform(
      navigator.userAgent || "",
      navigator.userAgentData?.platform || navigator.platform || ""
    );
    os.value = detected.os;
    label.value = LABELS[detected.os] || LABELS.unknown;

    const releases = await fetchReleases();
    if (!releases.length) return;

    // Prefer the latest desktop app release tag (app-vX.Y.Z or any vX.Y.Z with installers),
    // falling back to the latest core release tag (vX.Y.Z).
    const latestAppRelease = pickLatestByPredicate(
      releases,
      (r) =>
        /^app-v/i.test(r.tag_name || "") ||
        (/^v\d/i.test(r.tag_name || "") && hasDesktopInstaller(r.assets))
    );
    const latestCoreRelease = pickLatestByPredicate(releases, (r) => /^v\d/i.test(r.tag_name || ""));

    const primaryRelease = latestAppRelease || latestCoreRelease || releases[0];
    if (isTrustedReleasePageUrl(primaryRelease?.html_url)) {
      releasesPage.value = primaryRelease.html_url;
    }

    const candidates = [latestAppRelease, latestCoreRelease].filter(Boolean);
    for (const rel of candidates) {
      const asset = pickInstallerAsset(rel.assets || [], detected);
      if (asset && isTrustedReleaseDownloadUrl(asset.browser_download_url)) {
        href.value = asset.browser_download_url;
        checksumsUrl.value = pickChecksumsUrl(rel.assets || []);
        assetName.value = asset.name;
        rawTag.value = rel.tag_name || "";
        releaseTag.value = normalizeDisplayTag(rel.tag_name || "");
        isDirectDownload.value = true;
        return;
      }
    }

    if (primaryRelease) {
      rawTag.value = primaryRelease.tag_name || "";
      releaseTag.value = normalizeDisplayTag(primaryRelease.tag_name || "");
      checksumsUrl.value = pickChecksumsUrl(primaryRelease.assets || []);
      if (isTrustedReleasePageUrl(primaryRelease.html_url)) {
        href.value = primaryRelease.html_url;
      }
    }
  });

  return {
    os,
    label,
    href,
    checksumsUrl,
    assetName,
    releaseTag,
    rawTag,
    isDirectDownload,
    releasesPage,
  };
}

export function usePlatformDownloads() {
  const defaultEntry = () => ({
    href: RELEASES_FALLBACK_PAGE,
    checksumsUrl: "",
    assetName: "",
    releaseTag: "",
    isDirect: false,
  });

  const downloads = ref({
    win: defaultEntry(),
    mac: defaultEntry(),
    linux: defaultEntry(),
    android: defaultEntry(),
  });

  onMounted(async () => {
    const releases = await fetchReleases();
    if (!releases.length) return;

    const latestAppRelease = pickLatestByPredicate(
      releases,
      (r) =>
        /^app-v/i.test(r.tag_name || "") ||
        (/^v\d/i.test(r.tag_name || "") && hasDesktopInstaller(r.assets))
    );
    const latestCoreRelease = pickLatestByPredicate(releases, (r) => /^v\d/i.test(r.tag_name || ""));
    const primaryRelease = latestAppRelease || latestCoreRelease || releases[0];
    const candidates = [latestAppRelease, latestCoreRelease].filter(Boolean);
    const fallbackUrl = isTrustedReleasePageUrl(primaryRelease?.html_url)
      ? primaryRelease.html_url
      : RELEASES_FALLBACK_PAGE;
    const fallbackChecksumsUrl = pickChecksumsUrl(primaryRelease?.assets || []);
    const fallbackTag = primaryRelease ? normalizeDisplayTag(primaryRelease.tag_name || "") : "";

    const next = {};
    for (const platId of ["win", "mac", "linux", "android"]) {
      let resolved = {
        href: fallbackUrl,
        checksumsUrl: fallbackChecksumsUrl,
        assetName: "",
        releaseTag: fallbackTag,
        isDirect: false,
      };

      for (const rel of candidates) {
        const asset = pickInstallerAsset(rel.assets || [], {
          os: platId,
          arch: platId === "mac" || platId === "android" ? "aarch64" : "x86_64",
        });
        if (asset && isTrustedReleaseDownloadUrl(asset.browser_download_url)) {
          resolved = {
            href: asset.browser_download_url,
            checksumsUrl: pickChecksumsUrl(rel.assets || []),
            assetName: asset.name,
            releaseTag: normalizeDisplayTag(rel.tag_name || ""),
            isDirect: true,
          };
          break;
        }
      }

      next[platId] = resolved;
    }

    downloads.value = next;
  });

  return { downloads };
}
