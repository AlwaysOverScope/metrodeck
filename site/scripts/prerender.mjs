import fs from "node:fs";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const siteRoot = path.resolve(__dirname, "..");
const distDir = path.join(siteRoot, "dist");
const ssrDir = path.join(siteRoot, "dist-ssr");

// Use custom domain SITE_URL if set, otherwise Cloudflare Pages URL, otherwise default canonical
const rawSiteUrl =
  process.env.SITE_URL ||
  process.env.VITE_SITE_URL ||
  process.env.CF_PAGES_URL ||
  "https://metrodeck.app";

function validateSiteUrl(raw) {
  let parsed;
  try {
    parsed = new URL(raw);
  } catch {
    throw new Error(`Invalid SITE_URL: ${raw}`);
  }
  if (parsed.username || parsed.password || parsed.search || parsed.hash) {
    throw new Error(`SITE_URL must not contain credentials, query, or fragment: ${raw}`);
  }
  const host = parsed.hostname.toLowerCase();
  const isHttps = parsed.protocol === "https:";
  const isLocalHttp =
    parsed.protocol === "http:" && (host === "localhost" || host === "127.0.0.1");
  if (!isHttps && !isLocalHttp) {
    throw new Error(`SITE_URL must use https: (or http://localhost / 127.0.0.1): ${raw}`);
  }
  return `${parsed.origin}${parsed.pathname}`.replace(/\/+$/, "");
}

function safeJsonLdStringify(obj) {
  return JSON.stringify(obj)
    .replace(/</g, "\\u003c")
    .replace(/>/g, "\\u003e")
    .replace(/&/g, "\\u0026")
    .replace(/\u2028/g, "\\u2028")
    .replace(/\u2029/g, "\\u2029");
}

const siteUrl = validateSiteUrl(rawSiteUrl);
const sitePkg = JSON.parse(fs.readFileSync(path.join(siteRoot, "package.json"), "utf-8"));
const softwareVersion =
  typeof sitePkg?.version === "string" && /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$/.test(sitePkg.version.trim())
    ? sitePkg.version.trim()
    : "0.2.4";

function buildJsonLd(url, faqItems) {
  const graph = [
    {
      "@type": "Organization",
      "@id": `${url}/#organization`,
      name: "AlwaysOverScope",
      url: "https://github.com/AlwaysOverScope",
      sameAs: [
        "https://github.com/AlwaysOverScope",
        "https://github.com/AlwaysOverScope/metrodeck",
      ],
    },
    {
      "@type": "WebSite",
      "@id": `${url}/#website`,
      name: "MetroDeck",
      url: `${url}/`,
      description:
        "MetroDeck is an open-source, self-hosted Rust control plane for sandboxed AI coding agents, homelab telemetry, and offline-first approvals.",
      publisher: { "@id": `${url}/#organization` },
    },
    {
      "@type": "SoftwareApplication",
      "@id": `${url}/#software`,
      name: "MetroDeck",
      alternateName: "MetroDeck Control Plane",
      description:
        "Open-source, least-privilege Rust control plane for supervising AI coding agents (Claude Code, Codex CLI, Antigravity) inside isolated lock-ai sandboxes alongside Proxmox VE and UPS homelab telemetry, with NYC-subway-proof offline sync.",
      url: `${url}/`,
      downloadUrl: "https://github.com/AlwaysOverScope/metrodeck/releases",
      codeRepository: "https://github.com/AlwaysOverScope/metrodeck",
      applicationCategory: "DeveloperApplication",
      operatingSystem: "Linux, macOS, Windows, Android, Web",
      softwareVersion,
      license: [
        "https://opensource.org/license/mit",
        "https://opensource.org/license/apache-2-0",
      ],
      isAccessibleForFree: true,
      offers: {
        "@type": "Offer",
        price: "0",
        priceCurrency: "USD",
      },
      featureList: [
        "Fail-closed least-privilege Policy Prover (default deny)",
        "Zero-direct-internet lock-ai sandboxes via Firecracker, Bubblewrap, and QEMU",
        "Isolated AI provider credentials for Claude Code, Codex CLI, and Antigravity",
        "NYC-subway-proof offline SQLite WAL outbox with UUIDv7 idempotent deduplication",
        "2-phase human-in-the-loop approval workflows from Android and Desktop",
        "Homelab Proxmox VE, Docker, SSH, and NUT UPS power monitoring",
        "Pluggable custom tool SDK (mdt-sdk)",
      ],
      publisher: { "@id": `${url}/#organization` },
    },
    {
      "@type": "FAQPage",
      "@id": `${url}/#faq`,
      mainEntity: faqItems.map((item) => ({
        "@type": "Question",
        name: item.q,
        acceptedAnswer: {
          "@type": "Answer",
          text: item.a,
        },
      })),
    },
  ];

  return safeJsonLdStringify({ "@context": "https://schema.org", "@graph": graph });
}

async function run() {
  const entryPath = pathToFileURL(path.join(ssrDir, "entry-server.js")).href;
  const { render } = await import(entryPath);
  const { html: homeHtml, faqItems, legalDocs } = await render("/");

  const indexPath = path.join(distDir, "index.html");
  const rawTemplate = fs.readFileSync(indexPath, "utf-8");

  const jsonLdScript = `<script type="application/ld+json">${buildJsonLd(siteUrl, faqItems)}</script>`;
  const homePage = rawTemplate
    .replace("<!--app-html-->", () => homeHtml)
    .replace("<!--json-ld-->", () => jsonLdScript)
    .replaceAll("__SITE_URL__", () => siteUrl);

  fs.writeFileSync(indexPath, homePage, "utf-8");

  // Statically prerender standalone HTML pages for /privacy and /terms so Google OAuth
  // verification crawlers and search engines receive full semantic HTML with HTTP 200 OK.
  for (const [routePath, meta] of Object.entries(legalDocs || {})) {
    const { html: routeHtml } = await render(routePath);
    const canonical = `${siteUrl}${routePath}`;
    const routeJsonLd = safeJsonLdStringify({
      "@context": "https://schema.org",
      "@type": "WebPage",
      name: meta.title,
      url: canonical,
      description: meta.metaDescription,
      dateModified: new Date().toISOString().slice(0, 10),
      publisher: {
        "@type": "Organization",
        name: "AlwaysOverScope",
        url: `${siteUrl}/`,
      },
    });
    const escapeAttr = (s) =>
      String(s)
        .replace(/&/g, "&amp;")
        .replace(/"/g, "&quot;")
        .replace(/</g, "&lt;")
        .replace(/>/g, "&gt;");
    let routePage = rawTemplate
      .replace("<!--app-html-->", () => routeHtml)
      .replace("<!--json-ld-->", () => `<script type="application/ld+json">${routeJsonLd}</script>`)
      .replaceAll("__SITE_URL__", () => siteUrl)
      .replace(/<title>[^<]*<\/title>/, () => `<title>${escapeAttr(meta.metaTitle)}</title>`)
      .replace(
        /<meta name="description" content="[^"]*">/,
        () => `<meta name="description" content="${escapeAttr(meta.metaDescription)}">`
      )
      .replace(
        /<link rel="canonical" href="[^"]*">/,
        () => `<link rel="canonical" href="${escapeAttr(canonical)}">`
      )
      .replace(
        /<meta property="og:url" content="[^"]*">/,
        () => `<meta property="og:url" content="${escapeAttr(canonical)}">`
      )
      .replace(
        /<meta property="og:title" content="[^"]*">/,
        () => `<meta property="og:title" content="${escapeAttr(meta.metaTitle)}">`
      )
      .replace(
        /<meta property="og:description" content="[^"]*">/,
        () => `<meta property="og:description" content="${escapeAttr(meta.metaDescription)}">`
      );

    const outDir = path.join(distDir, routePath.replace(/^\/+/, ""));
    fs.mkdirSync(outDir, { recursive: true });
    fs.writeFileSync(path.join(outDir, "index.html"), routePage, "utf-8");
  }

  // Resolve __SITE_URL__ and __BUILD_DATE__ across static SEO/AEO assets in dist/
  const buildDate = new Date().toISOString().slice(0, 10);
  for (const file of ["robots.txt", "sitemap.xml", "llms.txt", "llms-full.txt"]) {
    const filePath = path.join(distDir, file);
    if (fs.existsSync(filePath)) {
      const content = fs
        .readFileSync(filePath, "utf-8")
        .replaceAll("__SITE_URL__", () => siteUrl)
        .replaceAll("__BUILD_DATE__", () => buildDate);
      fs.writeFileSync(filePath, content, "utf-8");
    }
  }

  // Clean temporary SSR bundle so dist/ contains pure Cloudflare Pages output
  fs.rmSync(ssrDir, { recursive: true, force: true, maxRetries: 4, retryDelay: 120 });
  console.log(
    `Prerendered MetroDeck static HTML (/, /privacy, /terms) + SEO/AEO assets for ${siteUrl}`
  );
}

run().catch((err) => {
  console.error(err);
  process.exit(1);
});
