<template>
  <section id="trust-boundary" class="section">
    <div class="container">
      <div class="section-head">
        <h2>Agents work in a box. You control the door.</h2>
      </div>

      <div class="isolation-grid">
        <!-- Untrusted Sandbox Zone -->
        <article class="iso-card iso-card--sandbox">
          <div class="ss-eyebrow">
            <span class="iso-icon iso-icon--sandbox" aria-hidden="true">
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                <path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z" />
                <path d="m3.3 7 8.7 5 8.7-5M12 22V12" />
              </svg>
            </span>
            <span class="ss-kicker mono">ISOLATED SANDBOX · LOCK-AI</span>
          </div>

          <h3 class="ss-headline">Zero direct internet.</h3>
          <p class="ss-copy">
            Agents run inside disposable microVMs or locked namespaces with isolated profiles
            and workspace-only mounts &mdash; they cannot roam your disk or call the internet directly.
          </p>

          <div class="iso-tags mono">
            <span>Firecracker</span>
            <span>Bubblewrap</span>
            <span>QEMU</span>
          </div>
        </article>

        <!-- Center Policy Gate -->
        <div class="iso-gate" aria-hidden="true">
          <span class="iso-gate-line"></span>
          <div class="iso-gate-badge">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
              <path d="M12 3 5 6v6c0 4.6 3 7.8 7 9 4-1.2 7-4.4 7-9V6l-7-3Z" />
              <path d="m9.5 12 1.8 1.8 3.6-3.8" />
            </svg>
            <span class="mono">DEFAULT DENY</span>
          </div>
          <span class="iso-gate-line"></span>
        </div>

        <!-- Trusted Host Zone -->
        <article class="iso-card iso-card--host">
          <div class="ss-eyebrow">
            <span class="iso-icon iso-icon--host" aria-hidden="true">
              <svg width="17" height="17" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
                <rect x="3" y="4" width="18" height="12" rx="2" />
                <path d="M2 20h20" />
              </svg>
            </span>
            <span class="ss-kicker mono">TRUSTED HOST · POLICY GATE</span>
          </div>

          <h3 class="ss-headline">Scoped grants &amp; 1-tap approvals.</h3>
          <p class="ss-copy">
            Every external tool and capability starts denied. Agents draft freely in the box,
            while real-world side effects pause for your approval and execute only with scoped TTL grants.
          </p>

          <div class="iso-tags mono">
            <span>Opt-in tools</span>
            <span>Scoped TTL</span>
            <span>Full audit log</span>
          </div>
        </article>
      </div>

      <!-- Optional Spicy Mode Callout -->
      <div class="iso-spicy-bar">
        <div class="iso-spicy-left">
          <span class="iso-spicy-icon" aria-hidden="true">
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round">
              <path d="M12 2c.5 4.2-3 6.2-3 10a5 5 0 0 0 10 0c0-3.2-2.2-5.4-3-7-.4 1.6-1.5 2.5-2.5 2.5.4-1.8.2-3.8-1.5-5.5Z" />
            </svg>
          </span>
          <div>
            <strong>OR&hellip; free them at your own risk <span class="iso-spicy-aside">(if you&rsquo;re feeling a little spicy)</span></strong>
            <p>Skip the sandbox anytime and run agents straight on your host or a dedicated VM with direct shell access.</p>
          </div>
        </div>
        <span class="pill pill--warn mono">OPTIONAL · UNRESTRICTED</span>
      </div>
    </div>
  </section>
</template>
