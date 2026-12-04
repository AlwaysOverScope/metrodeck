<template>
  <section id="trust-boundary" class="section">
    <div class="container">
      <div class="section-head">
        <span class="overline">01 // SAFETY FIRST</span>
        <h2>Agents work in a box. Your secrets stay out.</h2>
        <p>
          Nothing is allowed by default. Agents can prepare work inside an isolated sandbox, but only you can approve sending it.
        </p>
      </div>

      <div class="trust-grid">
        <div class="zone-card zone-card--sandbox">
          <div class="zone-head">
            <div>
              <div class="zone-title">Isolated Sandbox</div>
              <div class="zone-sub">Where AI agents run</div>
            </div>
            <span class="pill pill--agent">NO INTERNET</span>
          </div>

          <ul class="zone-list">
            <li>
              <div>
                <strong>Separate logins</strong>
                <span>Never touches your personal machine credentials.</span>
              </div>
              <span class="pill pill--sky">ISOLATED</span>
            </li>
            <li>
              <div>
                <strong>Drafts only</strong>
                <span>Can write code or prepare invoices when allowed.</span>
              </div>
              <span class="pill pill--ok">ALLOWED</span>
            </li>
            <li>
              <div>
                <strong>No secret access</strong>
                <span>API keys and send actions never enter the sandbox.</span>
              </div>
              <span class="pill pill--deny">BLOCKED</span>
            </li>
          </ul>
        </div>

        <div class="spi-bridge" aria-hidden="true">
          <div class="spi-line"></div>
          <div class="spi-node">
            <code>POLICY GATE</code>
            <span>Default Deny</span>
          </div>
          <div class="spi-line"></div>
        </div>

        <div class="zone-card zone-card--host">
          <div class="zone-head">
            <div>
              <div class="zone-title">Your Homelab Host</div>
              <div class="zone-sub">Where real actions happen</div>
            </div>
            <span class="pill pill--ok">YOU APPROVE</span>
          </div>

          <ul class="zone-list">
            <li>
              <div>
                <strong>Opt-in rules</strong>
                <span>Every tool and permission requires your sign-off.</span>
              </div>
              <span class="pill pill--ok">AUDITED</span>
            </li>
            <li>
              <div>
                <strong>One-tap approval</strong>
                <span>Sends invoices or pushes changes only after you tap approve.</span>
              </div>
              <span class="pill pill--warn">REVIEW</span>
            </li>
            <li>
              <div>
                <strong>Homelab visibility</strong>
                <span>Monitors Proxmox VMs, UPS power, and local voice tools.</span>
              </div>
              <span class="pill pill--sky">LOCAL</span>
            </li>
          </ul>
        </div>
      </div>
    </div>
  </section>
</template>
