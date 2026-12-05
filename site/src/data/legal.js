export const LEGAL_EFFECTIVE_DATE = "December 4, 2026";
export const LEGAL_ENTITY = "AlwaysOverScope";
export const LEGAL_PRODUCT = "MetroDeck";
export const LEGAL_SITE_URL = "https://metrodeck.app";
export const LEGAL_BROKER_URL = "https://auth.metrodeck.app";
export const LEGAL_REPO_URL = "https://github.com/AlwaysOverScope/metrodeck";
export const LEGAL_SUPPORT_EMAIL = "support@alwaysoverscope.com";
export const LEGAL_PRIVACY_EMAIL = "support@alwaysoverscope.com";
export const LEGAL_LEGAL_EMAIL = "support@alwaysoverscope.com";
export const LEGAL_SECURITY_EMAIL = "support@alwaysoverscope.com";

export const GOOGLE_LIMITED_USE_POLICY_URL =
  "https://developers.google.com/terms/api-services-user-data-policy";

export const PRIVACY_POLICY = {
  slug: "privacy",
  path: "/privacy",
  title: "Privacy Policy",
  metaTitle: "Privacy Policy | MetroDeck by AlwaysOverScope",
  metaDescription:
    "MetroDeck Privacy Policy and Google API Services User Data Policy Limited Use disclosure for the self-hosted MetroDeck control plane, metrodeck.app, and auth.metrodeck.app.",
  subtitle:
    "How AlwaysOverScope handles information across the MetroDeck open-source software, https://metrodeck.app, and the optional stateless OAuth2 + PKCE relay at https://auth.metrodeck.app.",
  effectiveDate: LEGAL_EFFECTIVE_DATE,
  summaryCards: [
    {
      label: "Architecture",
      value: "Local-first & self-hosted",
      detail: "Workspaces, SQLite WAL state, transcripts, and agent processes run on your own hardware.",
    },
    {
      label: "Central Database",
      value: "None",
      detail: "AlwaysOverScope operates no central user database, behavioral analytics, or advertising trackers.",
    },
    {
      label: "Google User Data",
      value: "Limited Use compliant",
      detail: "Scoped strictly to sign-in and drive.appdata sync. Never sold, advertised with, or sent to AI/LLM models.",
    },
  ],
  sections: [
    {
      id: "scope",
      heading: "1. Scope, Roles & Who We Are",
      paragraphs: [
        'This Privacy Policy describes how AlwaysOverScope (the operator and maintainers of the MetroDeck open-source project, "we," "us," or "our") handles information in connection with:',
      ],
      bullets: [
        "The MetroDeck public website and documentation hosted at https://metrodeck.app (including https://metrodeck.app/privacy and https://metrodeck.app/terms).",
        "The optional, stateless OAuth2 + PKCE relay hosted at https://auth.metrodeck.app.",
        "The MetroDeck open-source software suite (metrodeck-daemon, CLI tools, Desktop app, Android app, and self-hosted Web UI) distributed via GitHub Releases and source repositories.",
      ],
      afterParagraphs: [
        "Controller vs. Self-Hosted Roles: When you self-host MetroDeck on your workstation, homelab, or private servers, you — not AlwaysOverScope — are the independent data controller of all projects, source code, prompts, terminal sessions, and credentials stored on your infrastructure. Solely with respect to transient technical delivery and security of https://metrodeck.app and https://auth.metrodeck.app, AlwaysOverScope acts as the independent Data Controller, with Cloudflare, Inc. acting as our infrastructure processor. Please also review our Terms of Service at https://metrodeck.app/terms.",
      ],
    },
    {
      id: "no-telemetry",
      heading: "2. Information We Do Not Collect",
      paragraphs: [
        "MetroDeck is architected so that AlwaysOverScope never receives, inspects, or stores your private engineering workspace. Specifically, AlwaysOverScope does not collect, receive, or store:",
      ],
      bullets: [
        "Your source code, Git repositories, diffs, tasks, Markdown notes, or workspace files.",
        "Your AI agent prompts, conversation transcripts, terminal (tmux) output, or approval decisions.",
        "Your AI provider credentials, API keys, SSH keys, or third-party secret vault contents.",
        "Behavioral analytics, error-telemetry SDKs, advertising identifiers, or cross-site tracking cookies.",
      ],
    },
    {
      id: "google-api",
      heading: "3. Google API Services & Limited Use Disclosure",
      callout: {
        title: "Google API Services User Data Policy — Limited Use Disclosure",
        text: "MetroDeck's use and transfer to any other app of information received from Google APIs will adhere to Google API Services User Data Policy, including the Limited Use requirements.",
        linkLabel: "Google API Services User Data Policy",
        linkUrl: GOOGLE_LIMITED_USE_POLICY_URL,
      },
      paragraphs: [
        "If you choose to sign in with Google or enable optional Google Drive workspace sync, MetroDeck accesses only the minimum Google OAuth 2.0 scopes required for those user-facing features:",
      ],
      bullets: [
        "Google User Data Accessed — Identity (openid, email, profile): Your Google account unique subject identifier (sub), email address, and display name. Used solely to display your signed-in account inside MetroDeck and, if you enable OIDC authentication on your own self-hosted MetroDeck daemon, to authenticate your devices to your own daemon.",
        "Google User Data Accessed — App Data Folder (https://www.googleapis.com/auth/drive.appdata): Read and write access strictly limited to MetroDeck's own hidden application-data file (metrodeck-portable-bundle.json) inside your personal Google Drive appDataFolder. Depending on the sync features you enable, this secret-free JSON bundle contains your MetroDeck profile metadata (display name, email, linked-account and device list, UI preferences), project metadata, tasks, secret-scanned project Markdown notes (up to 256 KiB each), managed machine endpoints, deletion tombstones, and secret-free extension/integration/vault references (raw API tokens, passwords, and SSH keys are excluded). Under the default drive.appdata scope, MetroDeck cannot list, read, browse, or modify any other files or folders in your Google Drive.",
        "Storage & Protection of Google User Data: AlwaysOverScope operates no central database and never stores your Google profile data, Google OAuth tokens, or Drive appDataFolder files on servers controlled by AlwaysOverScope. Locally cached tokens and sync bundles remain on your own devices; network exchanges use HTTPS/TLS, S256 PKCE, HMAC-SHA256 signed state (10-minute TTL), and RS256 OIDC JWT verification. Note that metrodeck-portable-bundle.json is stored in your personal Google Drive appDataFolder as secret-free plaintext JSON protected by Google Drive's transport and at-rest encryption (not client-side E2EE).",
        "Sharing, Transfer & Zero AI/LLM Use: AlwaysOverScope does NOT sell, rent, advertise with, or transfer Google user data to third parties. MetroDeck NEVER sends Google user data (Google Drive appDataFolder contents, Google profile/email, or Google OAuth tokens) to third-party AI or LLM inference APIs (such as Anthropic, OpenAI, or Google AI/Gemini APIs), and NEVER uses Google user data (raw or derived) to develop, train, fine-tune, or improve generalized AI or machine learning models. Network transit involving Google OAuth credentials occurs solely to (i) transiently route OAuth2 PKCE code exchange and token refresh in memory through https://auth.metrodeck.app with zero persistent storage, and (ii) transmit your OIDC ID token directly from your device to your own self-hosted MetroDeck daemon when OIDC auth is enabled.",
        "Human Access Prohibition: No human at AlwaysOverScope reads or can access your Google Drive appDataFolder files or Google OAuth tokens, because AlwaysOverScope never stores them on any server we control.",
        "Retention & Deletion of Google User Data: The stateless OAuth relay at https://auth.metrodeck.app retains Google token payloads for zero seconds (transient request memory only). Locally cached tokens and bundles remain on your device until you sign out inside MetroDeck or clear app storage; metrodeck-portable-bundle.json remains in your personal Google Drive until you delete it. You can revoke MetroDeck's access at any time at https://myaccount.google.com/permissions and delete hidden app data in Google Drive via Settings > Manage Apps > MetroDeck > Options > Delete hidden app data.",
      ],
    },
    {
      id: "oauth-broker",
      heading: "4. Stateless OAuth2 + PKCE Relay (auth.metrodeck.app)",
      paragraphs: [
        "To let desktop and mobile MetroDeck binaries complete standard OAuth2 + PKCE flows with Google (and optionally GitHub or GitLab if enabled) without embedding confidential OAuth client secrets inside client binaries, AlwaysOverScope operates an optional stateless Cloudflare Worker at https://auth.metrodeck.app.",
      ],
      bullets: [
        "Zero persistent storage: The Worker has no database, no KV/D1/R2 storage, and no application-level logging of authorization codes, access tokens, refresh tokens, or ID tokens, and responds with Cache-Control: no-store. Token exchanges and refreshes pass transiently through Worker memory directly between your device and the OAuth provider.",
        "Strict redirect allowlist: The relay only redirects callbacks to loopback (http://127.0.0.1:<port> or http://localhost:<port>), Tailscale (*.ts.net or 100.64.0.0/10), or the metrodeck://auth/callback mobile deep link, protected by HMAC-SHA256 signed state and S256 PKCE.",
        "Transient infrastructure metadata: Because https://metrodeck.app and https://auth.metrodeck.app run on Cloudflare infrastructure, Cloudflare may transiently process standard network metadata (such as IP address, TLS/HTTP headers, and DDoS/rate-limit signals) in accordance with Cloudflare's Privacy Policy to protect availability and security.",
        "Direct configuration alternative: You are never required to use https://auth.metrodeck.app. You may configure your own OAuth Client ID directly in your self-hosted MetroDeck daemon or operate your own OAuth relay.",
      ],
    },
    {
      id: "local-and-network",
      heading: "5. Local Device Storage, Cookies & Direct Third-Party Connections",
      paragraphs: [
        "When you run MetroDeck, data stays on your devices or is transmitted directly from your devices to third-party services that you explicitly configure:",
      ],
      bullets: [
        "Local daemon & client storage: On your daemon host, MetroDeck stores workspace state in a local SQLite WAL database and stores OAuth token bundles and optional OAuth client secrets in local 0600-permissioned credential files under your host vault directory (never uploaded to AlwaysOverScope). On your desktop or mobile client, MetroDeck stores UI preferences, offline command outbox entries, prompt drafts, OAuth session tokens, cached Drive sync bundles, and recent offline transcript snapshots locally in WebView/browser localStorage and IndexedDB (metrodeck_durable_v1).",
        "Cookies & similar technologies: https://metrodeck.app sets zero advertising, analytics, or cross-site tracking cookies (Cloudflare's edge network may set strictly necessary security or bot-mitigation cookies solely to protect availability). Client localStorage and IndexedDB are used strictly as device-local storage for user-requested features.",
        "Release checks & fonts: The website and MetroDeck app send HTTPS requests to GitHub Releases (api.github.com / github.com) to check for newer versions and download release assets — unauthenticated by default, or authenticated with your connected GitHub integration token if configured (or a custom update manifest URL if you configure one). Both https://metrodeck.app and the MetroDeck app UI also load Inter and JetBrains Mono font files from Google Fonts (fonts.googleapis.com / fonts.gstatic.com).",
        "User-configured third-party providers: If you connect AI coding runtimes (Anthropic Claude, Google Gemini / Antigravity, OpenAI Codex), Git forges (GitHub, GitLab), secret vaults (Bitwarden Secrets Manager, 1Password, HashiCorp Vault, Infisical), or overlay networks (Tailscale, NetBird), your MetroDeck instance communicates directly with those providers under their respective privacy policies and terms.",
      ],
    },
    {
      id: "retention-deletion",
      heading: "6. Data Retention, Control & Deletion",
      paragraphs: [
        "Because AlwaysOverScope does not store your personal data on centralized servers, you maintain direct, immediate control over retention and deletion:",
      ],
      bullets: [
        "Local host & client data: Delete your local MetroDeck SQLite database and host vault/credentials directory, sign out in the app, or clear browser/app storage and uninstall MetroDeck at any time.",
        "Google OAuth & Drive appDataFolder: Revoke access at https://myaccount.google.com/permissions and delete MetroDeck's hidden application data in Google Drive via Settings > Manage Apps > MetroDeck.",
        "Zero server-side deletion queue: Because https://auth.metrodeck.app stores zero user records, revoking tokens with your identity provider and clearing local storage immediately removes all associated credentials.",
      ],
    },
    {
      id: "security",
      heading: "7. Security",
      paragraphs: [
        "MetroDeck includes user-configurable defense-in-depth mechanisms such as S256 PKCE OAuth verification, OIDC RS256 JWT validation, host 0600 credential file permissions, least-privilege policy controls, optional sandbox isolation, and optional Argon2id + ChaCha20-Poly1305 client-side encryption specifically for optional encrypted vault backups (vault.enc / vault-e2ee, stored on local/NAS/Git/peer backends — distinct from the plaintext secret-free Google Drive appDataFolder bundle).",
        "Security features depend on your configuration, deployment environment, and device security (including operating-system and WebView/browser protections for localStorage and IndexedDB where tokens and caches are stored). No software or network transmission is 100% immune to compromise, and all security mechanisms are provided without guarantee of absolute immunity from vulnerabilities or unauthorized access.",
      ],
    },
    {
      id: "rights-children",
      heading: "8. Legal Bases, International Transfers, Privacy Rights & Children",
      paragraphs: [
        "Legal Bases for Processing (EEA / UK / Switzerland): Where AlwaysOverScope acts as a Data Controller for https://metrodeck.app and https://auth.metrodeck.app, we rely on Article 6(1) of the GDPR / UK GDPR: (a) Contract / User-Requested Service (Art. 6(1)(b)) to transiently relay OAuth2 + PKCE token exchanges and refreshes when you initiate sign-in or sync; (b) Legitimate Interests (Art. 6(1)(f)) to serve static website content, deliver release links, and operate Cloudflare DDoS mitigation and abuse prevention (balanced against minimal transient network metadata and zero AlwaysOverScope retention); and (c) Consent (Art. 6(1)(a)) where you explicitly opt in to connect Google OAuth or Google Drive sync.",
        "International Data Transfers: Because https://metrodeck.app, https://auth.metrodeck.app (Cloudflare), GitHub Releases, and Google Fonts operate on global infrastructure including servers in the United States, transient network metadata (such as IP addresses) may be processed outside your country of residence. Where applicable for transfers from the EEA, UK, or Switzerland, these infrastructure providers rely on recognized transfer safeguards such as the EU-U.S. Data Privacy Framework (and UK/Swiss extensions) and/or Standard Contractual Clauses (SCCs).",
        "Your Privacy Rights (GDPR / UK GDPR / CCPA / CPRA): Depending on your jurisdiction, you may have rights to access, correct, export, or delete personal data; to restrict or object to processing based on legitimate interests; to withdraw consent at any time without affecting prior lawful processing; to be free from discrimination for exercising privacy rights; and, in the EEA/UK/Switzerland, to lodge a complaint with your local data protection supervisory authority (such as your national EU DPA or the UK ICO). AlwaysOverScope does not engage in automated decision-making or profiling with legal or similarly significant effects, does not sell or share personal information as defined under the CCPA/CPRA, does not use Sensitive Personal Information to infer characteristics, and inherently honors Global Privacy Control (GPC) and Do Not Track (DNT) signals by performing zero cross-site tracking.",
        "Children's Privacy: MetroDeck is a developer tool not directed to children under 13 (or the higher minimum digital-consent age in your jurisdiction, such as 16 in certain EEA member states). We do not knowingly collect personal information from children.",
      ],
    },
    {
      id: "changes-contact",
      heading: "9. Changes & Contact",
      paragraphs: [
        "We may update this Privacy Policy prospectively to reflect technical, legal, or operational changes by posting a revised version at https://metrodeck.app/privacy with an updated Effective Date.",
        "For private privacy inquiries, GDPR/UK GDPR/CCPA data-subject requests, or security vulnerability reports (no GitHub account or public posting required), email us at support@alwaysoverscope.com (security reports may also be submitted via private GitHub Security Advisories at https://github.com/AlwaysOverScope/metrodeck/security/advisories). Public, non-confidential bug reports may be filed at https://github.com/AlwaysOverScope/metrodeck/issues.",
      ],
    },
  ],
};

export const TERMS_OF_SERVICE = {
  slug: "terms",
  path: "/terms",
  title: "Terms of Service",
  metaTitle: "Terms of Service | MetroDeck by AlwaysOverScope",
  metaDescription:
    "Terms of Service governing MetroDeck websites (metrodeck.app), the optional stateless OAuth2 relay (auth.metrodeck.app), and AI coding agent responsibilities alongside our MIT OR Apache-2.0 open-source license.",
  subtitle:
    "Terms governing https://metrodeck.app, our trademarks, and the optional stateless OAuth2 relay at https://auth.metrodeck.app, alongside our MIT OR Apache-2.0 open-source license.",
  effectiveDate: LEGAL_EFFECTIVE_DATE,
  summaryCards: [
    {
      label: "Open-Source License",
      value: "MIT OR Apache-2.0",
      detail: "Source code and official binaries are dual-licensed; these Terms never restrict your OSS rights.",
    },
    {
      label: "Autonomous AI Agents",
      value: "Human-in-the-loop",
      detail: "You control sandboxing, backups, code review, security validation, and third-party API spend.",
    },
    {
      label: "Warranty & Liability",
      value: "AS IS · Strict cap",
      detail: "No warranty, no high-risk/safety-critical use, no SLA on free services, and strict damage exclusions.",
    },
  ],
  sections: [
    {
      id: "acceptance-and-oss",
      heading: "1. Acceptance & Open-Source License Precedence",
      paragraphs: [
        'These Terms of Service ("Terms") govern your access to and use of the MetroDeck websites (https://metrodeck.app), documentation, AlwaysOverScope trademarks, and the optional hosted OAuth2 + PKCE relay at https://auth.metrodeck.app (collectively, the "Hosted Services") operated by AlwaysOverScope (the operator and maintainers of the MetroDeck open-source project, "we," "us," or "our"). Your use of the Hosted Services is also subject to our Privacy Policy at https://metrodeck.app/privacy. By accessing or using the Hosted Services, you agree to these Terms.',
        "Open-Source License Precedence: MetroDeck's source code and official pre-built binaries are licensed under the dual MIT OR Apache-2.0 open-source license (see the repository LICENSE-MIT, LICENSE-APACHE, and Cargo.toml files). Nothing in these Terms restricts, limits, or overrides any rights granted to you under the MIT or Apache-2.0 licenses for either source or binary distributions. If any conflict exists between these Terms and the MIT or Apache-2.0 license with respect to the open-source software, the MIT or Apache-2.0 license controls for the software (which independently include full warranty disclaimers and liability exclusions), while these Terms strictly govern your use of the Hosted Services, websites, and AlwaysOverScope trademarks.",
      ],
    },
    {
      id: "eligibility-and-use",
      heading: "2. Eligibility & Acceptable Use",
      paragraphs: [
        "You represent that you are at least 18 years old (or the age of majority in your jurisdiction), or — if you are between the minimum digital-consent age in your jurisdiction (at least 13, or 16 where required in the EEA) and the age of majority — that you have your parent or legal guardian's permission and supervision to use the Hosted Services and agree to these Terms. If you accept these Terms on behalf of a company or organization, you represent that you have authority to bind that organization.",
        "You agree not to misuse the Hosted Services. In particular, you will not:",
      ],
      bullets: [
        "Abuse, overload, scrape, flood, DDoS, or attempt to bypass security, PKCE, or redirect-allowlist protections on https://auth.metrodeck.app or https://metrodeck.app.",
        "Use MetroDeck, the Hosted Services, or any connected AI agent to access systems, networks, repositories, or accounts without authorization, or to conduct unlawful, malicious, or infringing activities.",
        "Use the Hosted Services in violation of applicable export control, trade sanctions, or data protection laws.",
      ],
    },
    {
      id: "ai-agents-and-execution",
      heading: "3. AI Coding Agents, Autonomous Execution & High-Risk Exclusion",
      paragraphs: [
        "MetroDeck is a developer control plane that helps you supervise and orchestrate third-party AI coding agents, shell commands, Git workflows, and homelab/infrastructure tools on hardware you control. AI models are probabilistic and can generate incorrect, insecure, destructive, or infringing output. You explicitly acknowledge and agree that:",
      ],
      bullets: [
        "Human-in-the-loop requirement: MetroDeck is a productivity tool, not an autonomous substitute for qualified human engineering judgment. You are solely responsible for independently reviewing, testing, security-scanning, and validating all AI-generated code, diffs, shell commands, and configuration changes before merging or deploying to any environment.",
        "Execution blast radius & sandboxing: You are solely responsible for configuring isolation boundaries, container/VM sandboxes, file permissions, least-privilege policy rules, approval gates, and verified backups on your own machines and infrastructure. AlwaysOverScope has no control over your environment and assumes zero responsibility for unintended file deletion, corrupted databases, broken deployments, exposed secrets, or downtime caused by agent actions or misconfiguration.",
        "Third-party costs & usage limits: Autonomous or looped agent workflows can rapidly consume paid LLM tokens, cloud compute, storage, or third-party API quotas. You are 100% responsible for monitoring, capping, and paying all fees incurred with third-party AI, cloud, or infrastructure providers.",
        "Intellectual property & license compliance of AI outputs: Third-party AI models may generate code that resembles third-party copyrighted or copyleft-licensed material. AlwaysOverScope makes no representation or warranty of non-infringement and provides no IP indemnification for any AI-generated output or code processed via MetroDeck.",
        "No High-Risk or Safety-Critical Use: MetroDeck and the Hosted Services are NOT fault-tolerant and are NOT designed, manufactured, or intended for use in hazardous, safety-critical, or regulated environments requiring fail-safe performance — including nuclear facilities, aircraft navigation or communication, air traffic control, life-support or medical devices, weapons systems, industrial/SCADA/power-grid control, emergency response, or autonomous financial trading/settlement — where failure of the software or an AI agent could cause death, personal injury, severe physical/environmental harm, or catastrophic financial loss (\"High-Risk Activities\"). You agree not to use MetroDeck or the Hosted Services for High-Risk Activities, and AlwaysOverScope disclaims all express or implied fitness or liability for any such use.",
      ],
    },
    {
      id: "hosted-relay",
      heading: "4. Optional Hosted OAuth Relay & Availability",
      paragraphs: [
        "The hosted OAuth2 + PKCE relay at https://auth.metrodeck.app is provided free of charge as a convenience for desktop and mobile users. We provide no Service Level Agreement (SLA), uptime guarantee, or continuity guarantee for the relay or https://metrodeck.app. We may rate-limit traffic, block abusive clients, update supported providers, or modify or discontinue the hosted relay at any time without liability. You may always configure your own OAuth Client ID directly in your self-hosted MetroDeck daemon or run your own OAuth relay.",
      ],
    },
    {
      id: "third-party-services",
      heading: "5. Third-Party Services & Credentials",
      paragraphs: [
        "MetroDeck integrates with third-party platforms that you choose to connect (including Google, Anthropic, OpenAI, GitHub, GitLab, Bitwarden, 1Password, HashiCorp Vault, Infisical, Tailscale, NetBird, Proxmox VE, and Cloudflare). Those services are governed solely by their own terms and privacy policies. AlwaysOverScope is not responsible for the availability, security, pricing, policy changes, or data handling of any third-party service, and ensuring lawful authorization to access any connected account or system is solely your responsibility.",
      ],
    },
    {
      id: "ip-trademarks",
      heading: "6. User Content, Trademarks, Contributions & IP Notices",
      paragraphs: [
        "User Content: You retain all ownership and intellectual property rights in your source code, prompts, notes, repositories, and configurations. AlwaysOverScope claims no ownership over your data.",
        'Trademarks & Nominative Fair Use: The "MetroDeck" and "AlwaysOverScope" names, logos, and brand assets are trademarks or brand identifiers of AlwaysOverScope. While the MIT and Apache-2.0 licenses grant broad copyright rights to use, modify, and redistribute the software, they do not grant trademark rights to distribute modified forks under the official MetroDeck name or logo in a manner implying official endorsement. You may make truthful, descriptive statements indicating compatibility or origin (e.g., "built with MetroDeck" or "forked from MetroDeck") provided you do not imply official endorsement, sponsorship, or affiliation.',
        "Contributions & Feedback: Unless you explicitly state otherwise in writing, any code, patch, pull request, or documentation intentionally submitted for inclusion in a MetroDeck repository (as defined in Apache-2.0 Section 5) is licensed to AlwaysOverScope and all recipients under the dual MIT OR Apache-2.0 license without additional terms or conditions. If you submit non-code feature ideas or feedback, you grant AlwaysOverScope a perpetual, worldwide, irrevocable, royalty-free license to use and incorporate that feedback without attribution, confidentiality, or compensation.",
        "Copyright / DMCA & Trademark Notices: Send intellectual property or DMCA notices to support@alwaysoverscope.com (for hosted website issues) or via GitHub's DMCA takedown process for content hosted on github.com/AlwaysOverScope/metrodeck.",
      ],
    },
    {
      id: "warranty-disclaimer",
      heading: "7. Disclaimer of Warranties",
      paragraphs: [
        'TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, THE HOSTED SERVICES, METRODECK SOFTWARE, OFFICIAL BINARIES, DOCUMENTATION, AND OAUTH RELAY ARE PROVIDED "AS IS" AND "AS AVAILABLE," WITH ALL FAULTS AND WITHOUT WARRANTY OF ANY KIND. ALWAYSOVERSCOPE AND ITS MAINTAINERS AND CONTRIBUTORS EXPRESSLY DISCLAIM ALL WARRANTIES, WHETHER EXPRESS, IMPLIED, STATUTORY, OR OTHERWISE, INCLUDING ANY IMPLIED WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE, TITLE, QUIET ENJOYMENT, ACCURACY, SECURITY, AND NON-INFRINGEMENT, AS WELL AS ANY WARRANTIES ARISING OUT OF COURSE OF DEALING OR USAGE OF TRADE. WE DO NOT WARRANT THAT THE SOFTWARE OR HOSTED SERVICES WILL BE UNINTERRUPTED, ERROR-FREE, SECURE, OR FREE OF VULNERABILITIES, OR THAT ANY AI AGENT OUTPUT OR ACTION WILL BE SAFE, ACCURATE, OR NON-INFRINGING.',
      ],
    },
    {
      id: "limitation-of-liability",
      heading: "8. Limitation of Liability, Time-Bar & Class Waiver",
      paragraphs: [
        "TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, IN NO EVENT SHALL ALWAYSOVERSCOPE, ITS MAINTAINERS, AFFILIATES, OR OPEN-SOURCE CONTRIBUTORS BE LIABLE FOR ANY INDIRECT, INCIDENTAL, SPECIAL, CONSEQUENTIAL, EXEMPLARY, OR PUNITIVE DAMAGES, OR FOR ANY LOSS OF PROFITS, REVENUE, DATA, SOURCE CODE, GOODWILL, BUSINESS INTERRUPTION, CLOUD OR AI API CHARGES, SYSTEM FAILURE, OR COST OF SUBSTITUTE GOODS OR SERVICES, ARISING OUT OF OR RELATED TO THESE TERMS, METRODECK, OR THE HOSTED SERVICES, WHETHER BASED ON WARRANTY, CONTRACT, TORT (INCLUDING NEGLIGENCE), STRICT LIABILITY, OR ANY OTHER LEGAL THEORY, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGES.",
        "TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, ALWAYSOVERSCOPE'S AND ITS MAINTAINERS' AND CONTRIBUTORS' TOTAL CUMULATIVE AGGREGATE LIABILITY FOR ALL CLAIMS OF ANY KIND ARISING OUT OF OR RELATING TO THESE TERMS, METRODECK, OR THE HOSTED SERVICES SHALL NOT EXCEED THE GREATER OF (A) THE AMOUNT YOU ACTUALLY PAID TO ALWAYSOVERSCOPE FOR THE SPECIFIC SERVICE GIVING RISE TO THE CLAIM IN THE TWELVE (12) MONTHS PRECEDING THE EVENT, OR (B) TWENTY-FIVE U.S. DOLLARS ($25 USD) (OR ZERO DOLLARS ($0) TO THE EXTENT PERMITTED BY LAW FOR FREE OPEN-SOURCE SOFTWARE AND FREE HOSTED SERVICES). MULTIPLE CLAIMS SHALL NOT ENLARGE THIS LIMIT. THESE EXCLUSIONS AND LIMITATIONS APPLY EVEN IF ANY LIMITED REMEDY FAILS OF ITS ESSENTIAL PURPOSE AND FORM AN ESSENTIAL BASIS OF THE BARGAIN. SOME JURISDICTIONS DO NOT ALLOW THE EXCLUSION OR LIMITATION OF CERTAIN DAMAGES OR LIABILITY FOR GROSS NEGLIGENCE, WILLFUL MISCONDUCT, FRAUD, OR DEATH/PERSONAL INJURY; IN SUCH JURISDICTIONS, OUR LIABILITY IS LIMITED TO THE MINIMUM EXTENT PERMITTED BY LAW.",
        "One-Year Claim Limitation & Class Action Waiver: To the maximum extent permitted by applicable law, any claim or cause of action arising out of or relating to these Terms, MetroDeck, or the Hosted Services must be filed within one (1) year after such claim arose or be permanently barred. TO THE MAXIMUM EXTENT PERMITTED BY APPLICABLE LAW, YOU AND ALWAYSOVERSCOPE AGREE THAT ANY DISPUTE RESOLUTION PROCEEDINGS WILL BE CONDUCTED ONLY ON AN INDIVIDUAL BASIS AND NOT IN A CLASS, CONSOLIDATED, OR REPRESENTATIVE ACTION, AND EACH PARTY WAIVES ANY RIGHT TO A TRIAL BY JURY.",
      ],
    },
    {
      id: "indemnification",
      heading: "9. Indemnification",
      paragraphs: [
        "To the maximum extent permitted by applicable law — and, for individual consumers in jurisdictions where mandatory consumer protection laws restrict indemnification, solely to the extent permitted by such laws — you (and any business or organization on whose behalf you use MetroDeck or the Hosted Services) agree to defend, indemnify, and hold harmless AlwaysOverScope and its maintainers, contributors, and affiliates from and against any third-party claims, damages, liabilities, penalties, and reasonable attorneys' fees arising out of or related to: (a) your deployment, configuration, or operation of MetroDeck or any AI agent, shell command, or workflow orchestrated through MetroDeck; (b) any code, secret, or content executed, committed, exposed, or published via your infrastructure; (c) your breach of these Terms, applicable law, or any third-party service's terms; or (d) any allegation that your data, prompts, or outputs infringe or misappropriate third-party intellectual property, confidentiality, or privacy rights. AlwaysOverScope will provide prompt written notice of any indemnifiable claim and reserves the right to participate in or assume defense at its own expense; you may not settle any claim in a manner that admits fault or imposes any obligation on AlwaysOverScope without our prior written consent. AlwaysOverScope provides no indemnification of any kind for free open-source software or free Hosted Services.",
      ],
    },
    {
      id: "general",
      heading: "10. Export Controls, Governing Law, Survival & General Terms",
      paragraphs: [
        "Export Controls & Sanctions: You represent that you are not located in, or a resident or national of, any country or territory subject to comprehensive U.S. or applicable trade embargoes, and are not listed on any applicable government restricted-party list (such as the U.S. OFAC SDN list). You agree to comply with all applicable export control and sanctions laws.",
        "Governing Law: These Terms are governed by the laws of the United States and the State of New Jersey (where AlwaysOverScope operates), without regard to conflict-of-laws principles, except where mandatory local or consumer laws in your jurisdiction apply. Any permitted judicial dispute arising out of these Terms shall be brought in the state or federal courts of competent jurisdiction in New Jersey, unless otherwise required by mandatory applicable law.",
        "Survival, Entire Agreement, Assignment & Force Majeure: Sections 1 (Open-Source Precedence), 3 (AI Agents & High-Risk Exclusion), 5 (Third-Party Services), 6 (IP, Trademarks & Contributions), 7 (Warranty Disclaimer), 8 (Limitation of Liability, Time-Bar & Class Waiver), 9 (Indemnification), and 10 (General Terms) survive any termination or cessation of use. Together with our Privacy Policy (and, for open-source software, the applicable MIT or Apache-2.0 license), these Terms constitute the entire agreement regarding the Hosted Services and supersede prior oral or written understandings or marketing statements. If any provision is held unenforceable, it will be enforced to the maximum extent permissible and the remaining provisions will remain in full force. Failure to enforce any right is not a waiver. You may not assign these Terms without our prior written consent; AlwaysOverScope may assign these Terms in connection with entity formation, reorganization, merger, or transfer of the MetroDeck project. We are not liable for delays or failures caused by events beyond our reasonable control, including outages of third-party providers (such as Cloudflare, GitHub, or Google).",
        "Prospective Changes & Contact: We may update these Terms prospectively by posting a revised version at https://metrodeck.app/terms with an updated Effective Date; revised Terms do not apply retroactively to disputes that arose prior to the Effective Date. Continued use of the Hosted Services after the Effective Date constitutes acceptance. Questions regarding these Terms may be sent to support@alwaysoverscope.com or filed at https://github.com/AlwaysOverScope/metrodeck/issues.",
      ],
    },
  ],
};
