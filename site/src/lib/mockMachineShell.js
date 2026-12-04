// Interactive per-machine in-memory Linux shells for the landing page Machine Terminals section.
// Supports cd, ls [-la], pwd, cat, tree, find, grep, head, wc, touch, mkdir, rm, echo (> / >>),
// Tab autocomplete, Up/Down history, per-host commands (qm, docker, nvidia-smi, git, cargo, tmux),
// neofetch, and the /etc/<subpath> demo easter egg.

function createMachineFs(machineId) {
  if (machineId === "homelab") {
    return {
      homeDir: "/home/dev",
      startCwd: "/home/dev",
      user: "dev",
      host: "homelab",
      osName: "Proxmox VE 8.3 (Debian 12)",
      kernel: "Linux homelab 6.8.12-pve #1 SMP PREEMPT_DYNAMIC x86_64 GNU/Linux",
      uptime: "up 47 days, 6 hours, 19 minutes,  load average: 0.42, 0.38, 0.31",
      ipAddr: "10.100.0.12/24 (netbird0 · post-quantum WG)",
      mem: { total: "64Gi", used: "18.4Gi", free: "41.2Gi", avail: "45.6Gi" },
      df: [
        "Filesystem      Size  Used Avail Use% Mounted on",
        "rpool/ROOT      460G   62G  398G  14% /",
        "nvme-pool       3.6T  1.1T  2.5T  31% /storage3",
      ],
      fs: {
        type: "dir",
        children: {
          home: {
            type: "dir",
            children: {
              dev: {
                type: "dir",
                children: {
                  "README.md": {
                    type: "file",
                    content: `# Homelab Runbook\n\nProxmox node hosting isolated Firecracker agent VMs.\nConnected over post-quantum NetBird / WireGuard mesh.`,
                  },
                  "compose.yml": {
                    type: "file",
                    content: `services:\n  metrodeck-daemon:\n    image: ghcr.io/alwaysoverscope/metrodeck:latest\n    restart: unless-stopped\n  netbird:\n    image: netbirdio/netbird:latest\n    network_mode: host`,
                  },
                  scripts: {
                    type: "dir",
                    children: {
                      "ups-shutdown.sh": {
                        type: "file",
                        content: `#!/usr/bin/env bash\n# Gracefully suspend VMs if UPS battery < 20%\nqm shutdown 101 && qm shutdown 102 && systemctl poweroff`,
                      },
                    },
                  },
                  "vm-templates": {
                    type: "dir",
                    children: {
                      "ubuntu-sandbox.conf": {
                        type: "file",
                        content: `cores: 4\nmemory: 8192\nnet0: virtio,bridge=vmbr1,firewall=1\n# default-deny outbound egress`,
                      },
                    },
                  },
                },
              },
            },
          },
          etc: {
            type: "dir",
            children: {
              hosts: {
                type: "file",
                content: `127.0.0.1   localhost homelab\n10.100.0.12 homelab.mesh\n10.100.0.25 render-farm.mesh`,
              },
              "os-release": {
                type: "file",
                content: `PRETTY_NAME="Proxmox VE 8.3 (Debian GNU/Linux 12)"\nID=debian\nVERSION_CODENAME=bookworm`,
              },
            },
          },
        },
      },
    };
  }

  if (machineId === "render-farm") {
    return {
      homeDir: "/home/deploy",
      startCwd: "/srv/app",
      user: "deploy",
      host: "render-farm",
      osName: "Ubuntu 24.04.1 LTS (Hetzner Cloud)",
      kernel: "Linux render-farm 6.8.0-49-generic #49-Ubuntu SMP x86_64 GNU/Linux",
      uptime: "up 32 days, 11 hours, 04 minutes,  load average: 0.85, 0.72, 0.68",
      ipAddr: "10.100.0.25/24 (netbird0 · post-quantum WG)",
      mem: { total: "32Gi", used: "6.4Gi", free: "21.8Gi", avail: "25.6Gi" },
      df: [
        "Filesystem      Size  Used Avail Use% Mounted on",
        "/dev/vda1       160G   42G  118G  27% /",
        "/dev/sdb1       500G  128G  372G  26% /srv/app",
      ],
      fs: {
        type: "dir",
        children: {
          home: {
            type: "dir",
            children: {
              deploy: {
                type: "dir",
                children: {
                  ".profile": { type: "file", content: `export PATH="$HOME/.local/bin:$PATH"` },
                },
              },
            },
          },
          srv: {
            type: "dir",
            children: {
              app: {
                type: "dir",
                children: {
                  "docker-compose.yml": {
                    type: "file",
                    content: `services:\n  billing-api:\n    image: registry.internal/billing:0.4.2\n  worker-queue:\n    image: registry.internal/worker:0.4.2\n  caddy-edge:\n    image: caddy:2-alpine`,
                  },
                  Caddyfile: {
                    type: "file",
                    content: `api.internal.example {\n  reverse_proxy billing-api:8080\n}`,
                  },
                  logs: {
                    type: "dir",
                    children: {
                      "billing-api.log": {
                        type: "file",
                        content: `[18:14:02] INFO  listening on 0.0.0.0:8080\n[18:15:08] INFO  idempotency ledger ready (SQLite WAL)\n[18:17:44] INFO  healthcheck 200 OK (1.2ms)`,
                      },
                    },
                  },
                  releases: {
                    type: "dir",
                    children: {
                      "v0.4.2.json": {
                        type: "file",
                        content: `{\n  "version": "0.4.2",\n  "deployed_by": "metrodeck-host-gate",\n  "status": "healthy"\n}`,
                      },
                    },
                  },
                },
              },
            },
          },
          etc: {
            type: "dir",
            children: {
              hosts: {
                type: "file",
                content: `127.0.0.1   localhost render-farm\n10.100.0.12 homelab.mesh`,
              },
              "os-release": {
                type: "file",
                content: `PRETTY_NAME="Ubuntu 24.04.1 LTS"\nID=ubuntu\nVERSION_CODENAME=noble`,
              },
            },
          },
        },
      },
    };
  }

  // workstation (Local)
  return {
    homeDir: "/home/dev",
    startCwd: "/home/dev/contract-a",
    user: "dev",
    host: "workstation",
    osName: "MetroDeck Workstation (Linux)",
    kernel: "Linux workstation 6.11.4 #1 SMP PREEMPT_DYNAMIC x86_64 GNU/Linux",
    uptime: "up 3 days, 14 hours, 22 minutes,  load average: 0.51, 0.44, 0.39",
    ipAddr: "10.100.0.4/24 (netbird0 · local daemon :8420)",
    mem: { total: "32Gi", used: "11.2Gi", free: "14.6Gi", avail: "20.8Gi" },
    df: [
      "Filesystem      Size  Used Avail Use% Mounted on",
      "/dev/nvme0n1p2  1.8T  612G  1.2T  34% /",
    ],
    fs: {
      type: "dir",
      children: {
        home: {
          type: "dir",
          children: {
            dev: {
              type: "dir",
              children: {
                "contract-a": {
                  type: "dir",
                  children: {
                    "Cargo.toml": {
                      type: "file",
                      content: `[package]\nname = "contract-a-billing"\nversion = "0.4.2"\nedition = "2021"\n\n[dependencies]\nserde = { version = "1", features = ["derive"] }`,
                    },
                    "README.md": {
                      type: "file",
                      content: `# Contract A — Billing\n\nIdempotent billing service managed with MetroDeck.\nRun \`cargo test\` or inspect \`crates/billing/src/invoice.rs\`.`,
                    },
                    drafts: {
                      type: "dir",
                      children: {
                        "invoice-1042.json": {
                          type: "file",
                          content: `{\n  "invoice_id": "INV-1042",\n  "client": "XYZ Corp",\n  "amount_usd": 4250,\n  "status": "awaiting_host_approval"\n}`,
                        },
                      },
                    },
                    crates: {
                      type: "dir",
                      children: {
                        billing: {
                          type: "dir",
                          children: {
                            src: {
                              type: "dir",
                              children: {
                                "invoice.rs": {
                                  type: "file",
                                  content: `pub fn send_invoice(id: &str, req_id: &str) -> Result<Ack, Error> {\n    if let Some(hit) = self.ledger.get(req_id)? {\n        return Ok(hit);\n    }\n    self.host_gate.request_approval("invoice.send", id)\n}`,
                                },
                              },
                            },
                          },
                        },
                      },
                    },
                  },
                },
              },
            },
          },
        },
        etc: {
          type: "dir",
          children: {
            hosts: {
              type: "file",
              content: `127.0.0.1   localhost workstation\n10.100.0.12 homelab.mesh\n10.100.0.25 render-farm.mesh`,
            },
            "os-release": {
              type: "file",
              content: `PRETTY_NAME="Ubuntu 24.04.1 LTS"\nID=ubuntu`,
            },
          },
        },
      },
    },
  };
}

const KNOWN_COMMANDS = [
  "help",
  "ls",
  "cd",
  "pwd",
  "cat",
  "echo",
  "touch",
  "mkdir",
  "rm",
  "tree",
  "find",
  "grep",
  "head",
  "wc",
  "clear",
  "whoami",
  "id",
  "hostname",
  "uname",
  "uptime",
  "free",
  "df",
  "ps",
  "env",
  "ip",
  "date",
  "history",
  "neofetch",
  "fastfetch",
  "qm",
  "pveversion",
  "docker",
  "nvidia-smi",
  "tmux",
  "git",
  "cargo",
  "curl",
  "ssh",
  "sudo",
];

function tokenize(input) {
  const tokens = [];
  let cur = "";
  let quote = null;
  for (let i = 0; i < input.length; i++) {
    const ch = input[i];
    if (quote) {
      if (ch === quote) quote = null;
      else cur += ch;
    } else if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur) {
        tokens.push(cur);
        cur = "";
      }
    } else {
      cur += ch;
    }
  }
  if (cur) tokens.push(cur);
  return tokens;
}

export function createMachineShell(machineId) {
  const spec = createMachineFs(machineId);
  const fsRoot = spec.fs;
  let cwd = spec.startCwd;
  let prevCwd = cwd;
  const cmdHistory = [];

  function normalizePath(rawPath) {
    if (!rawPath || rawPath === "~") return spec.homeDir;
    let p = rawPath;
    if (p.startsWith("~/")) p = `${spec.homeDir}/${p.slice(2)}`;
    if (!p.startsWith("/")) p = `${cwd}/${p}`;
    const parts = [];
    for (const seg of p.split("/")) {
      if (!seg || seg === ".") continue;
      if (seg === "..") parts.pop();
      else parts.push(seg);
    }
    return "/" + parts.join("/");
  }

  function getNode(absPath) {
    if (absPath === "/") return fsRoot;
    const parts = absPath.split("/").filter(Boolean);
    let node = fsRoot;
    for (const part of parts) {
      if (!node || node.type !== "dir" || !node.children[part]) return null;
      node = node.children[part];
    }
    return node;
  }

  function getParent(absPath) {
    const parts = absPath.split("/").filter(Boolean);
    const name = parts.pop();
    const parentPath = "/" + parts.join("/");
    return { parent: getNode(parentPath), parentPath, name };
  }

  function formatPromptPath() {
    if (cwd === spec.homeDir) return "~";
    if (cwd.startsWith(`${spec.homeDir}/`)) return "~/" + cwd.slice(spec.homeDir.length + 1);
    return cwd;
  }

  function getPrompt() {
    return `${spec.user}@${spec.host}:${formatPromptPath()}$`;
  }

  function listTree(node, prefix = "", out = []) {
    const entries = Object.entries(node.children || {})
      .filter(([k]) => !k.startsWith("."))
      .sort(([a, na], [b, nb]) => (na.type === nb.type ? a.localeCompare(b) : na.type === "dir" ? -1 : 1));
    entries.forEach(([name, child], idx) => {
      const last = idx === entries.length - 1;
      const branch = last ? "└── " : "├── ";
      out.push({
        kind: child.type === "dir" ? "sky" : "out",
        text: `${prefix}${branch}${name}${child.type === "dir" ? "/" : ""}`,
      });
      if (child.type === "dir") {
        listTree(child, prefix + (last ? "    " : "│   "), out);
      }
    });
    return out;
  }

  function walkFiles(node, basePath, out = []) {
    for (const [name, child] of Object.entries(node.children || {})) {
      const p = basePath === "." ? name : `${basePath}/${name}`;
      out.push({ path: p, node: child });
      if (child.type === "dir") walkFiles(child, p, out);
    }
    return out;
  }

  function autocomplete(input) {
    const raw = input || "";
    const parts = raw.split(/\s+/);
    if (parts.length <= 1) {
      const prefix = parts[0] || "";
      const hits = KNOWN_COMMANDS.filter((c) => c.startsWith(prefix));
      if (hits.length === 1) return { value: hits[0] + " ", suggestions: [] };
      return { value: raw, suggestions: hits.slice(0, 8) };
    }
    const last = parts[parts.length - 1];
    const slashIdx = last.lastIndexOf("/");
    const dirPart = slashIdx >= 0 ? last.slice(0, slashIdx + 1) : "";
    const basePrefix = slashIdx >= 0 ? last.slice(slashIdx + 1) : last;
    const targetDir = normalizePath(dirPart || ".");
    const dirNode = getNode(targetDir);
    if (!dirNode || dirNode.type !== "dir") return { value: raw, suggestions: [] };

    const names = Object.keys(dirNode.children).filter(
      (n) => n.startsWith(basePrefix) && (basePrefix.startsWith(".") || !n.startsWith("."))
    );
    if (names.length === 1) {
      const match = names[0];
      const suffix = dirNode.children[match].type === "dir" ? "/" : "";
      parts[parts.length - 1] = `${dirPart}${match}${suffix}`;
      return { value: parts.join(" "), suggestions: [] };
    }
    return { value: raw, suggestions: names.slice(0, 8) };
  }

  const isDemoSystemPath = (absPath) =>
    /^\/(etc\/.+|var|usr|proc|sys|dev|tmp|root|opt|bin|sbin|lib|lib64|boot|mnt|run)(\/|$)/.test(absPath);

  function exec(rawInput) {
    const trimmed = (rawInput || "").trim();
    if (!trimmed) return { lines: [], clear: false };

    cmdHistory.push(trimmed);

    let redirectMode = null;
    let redirectTarget = null;
    let cmdPart = trimmed;
    const redirMatch = trimmed.match(/^(.*?)\s*(>>|>)\s*([^\s]+)\s*$/);
    if (redirMatch) {
      cmdPart = redirMatch[1].trim();
      redirectMode = redirMatch[2];
      redirectTarget = redirMatch[3];
    }

    const args = tokenize(cmdPart);
    const cmd = (args[0] || "").toLowerCase();
    const rest = args.slice(1);
    const out = [];

    const writeLines = (lines) => {
      if (redirectMode && redirectTarget) {
        const abs = normalizePath(redirectTarget);
        const { parent, name } = getParent(abs);
        if (!parent || parent.type !== "dir" || !name) {
          out.push({ kind: "deny", text: `bash: ${redirectTarget}: No such directory` });
          return;
        }
        const text = lines.map((l) => l.text).join("\n");
        if (redirectMode === ">>" && parent.children[name]?.type === "file") {
          parent.children[name].content += (parent.children[name].content ? "\n" : "") + text;
        } else {
          parent.children[name] = { type: "file", content: text };
        }
        return;
      }
      out.push(...lines);
    };

    if (cmd === "clear") return { lines: [], clear: true };

    if (cmd === "help") {
      writeLines([
        { kind: "sky", text: `MetroDeck Shell · ${spec.host} (${spec.osName})` },
        { kind: "out", text: "files:   ls [-la], cd, pwd, cat, tree, find, grep, touch, mkdir, rm, echo" },
        { kind: "out", text: "system:  neofetch, uptime, df -h, free -h, ps, ip, env, uname -a, history" },
        { kind: "ok", text: "host:    qm list, docker ps, nvidia-smi, tmux ls, git status, cargo test" },
        { kind: "warn", text: "try:     cd /etc, cat ~/.ssh/id_rsa, neofetch, tree" },
      ]);
      return { lines: out, clear: false };
    }

    if (cmd === "pwd") {
      writeLines([{ kind: "out", text: cwd }]);
      return { lines: out, clear: false };
    }
    if (cmd === "whoami") {
      writeLines([{ kind: "out", text: spec.user }]);
      return { lines: out, clear: false };
    }
    if (cmd === "id") {
      writeLines([{ kind: "out", text: `uid=1000(${spec.user}) gid=1000(${spec.user}) groups=1000(${spec.user}),998(docker)` }]);
      return { lines: out, clear: false };
    }
    if (cmd === "hostname") {
      writeLines([{ kind: "out", text: spec.host }]);
      return { lines: out, clear: false };
    }
    if (cmd === "uname") {
      writeLines([{ kind: "out", text: rest.includes("-a") ? spec.kernel : "Linux" }]);
      return { lines: out, clear: false };
    }
    if (cmd === "uptime") {
      writeLines([{ kind: "ok", text: spec.uptime }]);
      return { lines: out, clear: false };
    }
    if (cmd === "date") {
      writeLines([{ kind: "out", text: new Date().toUTCString() }]);
      return { lines: out, clear: false };
    }
    if (cmd === "free") {
      writeLines([
        { kind: "out", text: "               total        used        free      available" },
        { kind: "ok", text: `Mem:           ${spec.mem.total.padEnd(10)}  ${spec.mem.used.padEnd(10)}  ${spec.mem.free.padEnd(10)}  ${spec.mem.avail}` },
      ]);
      return { lines: out, clear: false };
    }
    if (cmd === "df") {
      writeLines(spec.df.map((line, i) => ({ kind: i === 0 ? "out" : "ok", text: line })));
      return { lines: out, clear: false };
    }
    if (cmd === "ip" || cmd === "ifconfig") {
      writeLines([
        { kind: "out", text: "1: lo: <LOOPBACK,UP> inet 127.0.0.1/8 scope host lo" },
        { kind: "ok", text: `2: netbird0: <POINTOPOINT,UP> inet ${spec.ipAddr}` },
      ]);
      return { lines: out, clear: false };
    }
    if (cmd === "env") {
      writeLines([
        { kind: "out", text: `USER=${spec.user}` },
        { kind: "out", text: `HOME=${spec.homeDir}` },
        { kind: "out", text: `HOST=${spec.host}` },
        { kind: "ok", text: "METRODECK_VPN=netbird-post-quantum" },
      ]);
      return { lines: out, clear: false };
    }
    if (cmd === "ps") {
      writeLines([
        { kind: "out", text: "  PID USER     STAT  COMMAND" },
        { kind: "ok", text: "  412 root     Ssl   /usr/local/bin/metrodeck-infra" },
        { kind: "out", text: "  804 root     Ssl   /usr/bin/netbird service run" },
        { kind: "out", text: ` 1420 ${spec.user.padEnd(8)} Ss+   tmux: server (2 sessions)` },
      ]);
      return { lines: out, clear: false };
    }
    if (cmd === "history") {
      writeLines(cmdHistory.map((h, i) => ({ kind: "out", text: `  ${i + 1}  ${h}` })));
      return { lines: out, clear: false };
    }
    if (cmd === "neofetch" || cmd === "fastfetch") {
      writeLines([
        { kind: "sky", text: `   ◉───◉    ${spec.user}@${spec.host}` },
        { kind: "sky", text: `   │ ◉ │    OS: ${spec.osName}` },
        { kind: "ok", text: `   ◉───◉    Mesh: ${spec.ipAddr}` },
        { kind: "out", text: `            Memory: ${spec.mem.used} / ${spec.mem.total} · Shell: bash (via MetroDeck)` },
      ]);
      return { lines: out, clear: false };
    }
    if (cmd === "echo") {
      writeLines([{ kind: "out", text: rest.join(" ") }]);
      return { lines: out, clear: false };
    }

    if (cmd === "cd") {
      const target = rest[0] || "~";
      const next = target === "-" ? prevCwd : normalizePath(target);
      const node = getNode(next);
      if (!node) {
        if (isDemoSystemPath(next)) {
          out.push({ kind: "warn", text: `cd: ${target}: Sadly this is just a demo, not a real VM` });
        } else {
          out.push({ kind: "deny", text: `cd: ${target}: No such file or directory` });
        }
      } else if (node.type !== "dir") {
        out.push({ kind: "deny", text: `cd: ${target}: Not a directory` });
      } else {
        prevCwd = cwd;
        cwd = next;
      }
      return { lines: out, clear: false };
    }

    if (cmd === "ls") {
      const flags = rest.filter((a) => a.startsWith("-")).join("");
      const showAll = flags.includes("a");
      const longFmt = flags.includes("l");
      const pathArg = rest.find((a) => !a.startsWith("-"));
      const abs = pathArg ? normalizePath(pathArg) : cwd;
      const node = getNode(abs);
      if (!node) {
        if (isDemoSystemPath(abs)) {
          out.push({ kind: "warn", text: `ls: ${pathArg}: Sadly this is just a demo, not a real VM` });
        } else {
          out.push({ kind: "deny", text: `ls: cannot access '${pathArg}': No such file or directory` });
        }
        return { lines: out, clear: false };
      }
      if (node.type === "file") {
        writeLines([{ kind: "out", text: pathArg || abs }]);
        return { lines: out, clear: false };
      }
      const entries = Object.entries(node.children || {})
        .filter(([k]) => showAll || !k.startsWith("."))
        .sort(([a, na], [b, nb]) => (na.type === nb.type ? a.localeCompare(b) : na.type === "dir" ? -1 : 1));
      if (longFmt) {
        writeLines(
          entries.map(([name, child]) => ({
            kind: child.type === "dir" ? "sky" : "out",
            text: `${child.type === "dir" ? "drwxr-xr-x" : "-rw-r--r--"}  ${spec.user}  ${String(
              child.type === "dir" ? 4096 : (child.content || "").length
            ).padStart(5)}  ${name}${child.type === "dir" ? "/" : ""}`,
          }))
        );
      } else {
        const line = entries.map(([name, child]) => `${name}${child.type === "dir" ? "/" : ""}`).join("   ");
        writeLines([{ kind: "sky", text: line || "(empty)" }]);
      }
      return { lines: out, clear: false };
    }

    if (cmd === "tree") {
      const target = rest[0] ? normalizePath(rest[0]) : cwd;
      const node = getNode(target);
      if (!node || node.type !== "dir") {
        out.push({ kind: "deny", text: `tree: ${rest[0] || "."}: Not a directory` });
        return { lines: out, clear: false };
      }
      writeLines([{ kind: "sky", text: rest[0] || "." }, ...listTree(node)]);
      return { lines: out, clear: false };
    }

    if (cmd === "cat" || cmd === "head") {
      const target = rest.find((a) => !a.startsWith("-"));
      if (!target) {
        out.push({ kind: "deny", text: `${cmd}: missing file operand` });
        return { lines: out, clear: false };
      }
      if (target.includes(".ssh") || target.includes("id_rsa") || target.includes("shadow")) {
        out.push({ kind: "warn", text: `${cmd}: ${target}: Permission denied — keys stay in your encrypted keyring` });
        return { lines: out, clear: false };
      }
      const abs = normalizePath(target);
      const node = getNode(abs);
      if (!node) {
        if (isDemoSystemPath(abs)) {
          out.push({ kind: "warn", text: `${cmd}: ${target}: Sadly this is just a demo, not a real VM` });
        } else {
          out.push({ kind: "deny", text: `${cmd}: ${target}: No such file or directory` });
        }
        return { lines: out, clear: false };
      }
      if (node.type === "dir") {
        out.push({ kind: "deny", text: `${cmd}: ${target}: Is a directory` });
        return { lines: out, clear: false };
      }
      const contentLines = (node.content || "").split("\n");
      const sliced = cmd === "head" ? contentLines.slice(0, 5) : contentLines;
      writeLines(sliced.map((line) => ({ kind: "out", text: line })));
      return { lines: out, clear: false };
    }

    if (cmd === "find") {
      const node = getNode(cwd);
      const files = walkFiles(node, ".");
      writeLines(files.map((f) => ({ kind: f.node.type === "dir" ? "sky" : "out", text: `./${f.path}` })));
      return { lines: out, clear: false };
    }

    if (cmd === "grep") {
      const pattern = rest[0];
      if (!pattern) {
        out.push({ kind: "deny", text: "grep: missing search pattern" });
        return { lines: out, clear: false };
      }
      const node = getNode(cwd);
      const hits = [];
      for (const f of walkFiles(node, ".")) {
        if (f.node.type !== "file") continue;
        (f.node.content || "").split("\n").forEach((line, i) => {
          if (line.toLowerCase().includes(pattern.toLowerCase())) {
            hits.push({ kind: "ok", text: `${f.path}:${i + 1}: ${line}` });
          }
        });
      }
      writeLines(hits.length ? hits : [{ kind: "out", text: `(no matches for '${pattern}')` }]);
      return { lines: out, clear: false };
    }

    if (cmd === "wc") {
      const target = rest.find((a) => !a.startsWith("-"));
      const node = target ? getNode(normalizePath(target)) : null;
      if (!node || node.type !== "file") {
        out.push({ kind: "deny", text: `wc: ${target || ""}: No such file` });
        return { lines: out, clear: false };
      }
      const text = node.content || "";
      const l = text ? text.split("\n").length : 0;
      const w = text.trim() ? text.trim().split(/\s+/).length : 0;
      writeLines([{ kind: "out", text: `  ${l}  ${w}  ${text.length} ${target}` }]);
      return { lines: out, clear: false };
    }

    if (cmd === "touch") {
      const target = rest[0];
      if (!target) return { lines: [{ kind: "deny", text: "touch: missing file operand" }], clear: false };
      const abs = normalizePath(target);
      const { parent, name } = getParent(abs);
      if (!parent || parent.type !== "dir" || !name) {
        out.push({ kind: "deny", text: `touch: cannot touch '${target}': No such directory` });
      } else if (!parent.children[name]) {
        parent.children[name] = { type: "file", content: "" };
      }
      return { lines: out, clear: false };
    }

    if (cmd === "mkdir") {
      const target = rest.find((a) => !a.startsWith("-"));
      if (!target) return { lines: [{ kind: "deny", text: "mkdir: missing operand" }], clear: false };
      const abs = normalizePath(target);
      const { parent, name } = getParent(abs);
      if (!parent || parent.type !== "dir" || !name) {
        out.push({ kind: "deny", text: `mkdir: cannot create directory '${target}'` });
      } else if (!parent.children[name]) {
        parent.children[name] = { type: "dir", children: {} };
      }
      return { lines: out, clear: false };
    }

    if (cmd === "rm") {
      const target = rest.find((a) => !a.startsWith("-"));
      if (!target) return { lines: [{ kind: "deny", text: "rm: missing operand" }], clear: false };
      const abs = normalizePath(target);
      if (abs === "/" || abs === "/home" || abs === spec.homeDir || abs === "/etc") {
        out.push({ kind: "warn", text: "rm: nice try — rootfs is protected in demo mode" });
        return { lines: out, clear: false };
      }
      const { parent, name } = getParent(abs);
      if (!parent || !parent.children[name]) {
        out.push({ kind: "deny", text: `rm: cannot remove '${target}': No such file or directory` });
      } else {
        delete parent.children[name];
      }
      return { lines: out, clear: false };
    }

    if (cmd === "qm" || cmd === "pveversion") {
      if (machineId !== "homelab") {
        out.push({ kind: "out", text: `bash: ${cmd}: command not found on ${spec.host} (switch to homelab tab)` });
        return { lines: out, clear: false };
      }
      if (cmd === "pveversion") {
        writeLines([{ kind: "ok", text: "pve-manager/8.3.2/3e76eec21c4a14a7 (running kernel: 6.8.12-pve)" }]);
      } else {
        writeLines([
          { kind: "out", text: "VMID  NAME         STATUS    MEM" },
          { kind: "ok", text: " 101  agent-sb-41  running   8G" },
          { kind: "ok", text: " 102  agent-sb-42  running   8G" },
          { kind: "out", text: " 103  postgres     running   4G" },
        ]);
      }
      return { lines: out, clear: false };
    }

    if (cmd === "docker") {
      const sub = (rest[0] || "ps").toLowerCase();
      if (sub === "logs") {
        writeLines([
          { kind: "out", text: "[18:15:08] INFO  billing-api: idempotency check OK" },
          { kind: "ok", text: "[18:17:44] INFO  billing-api: 200 OK /healthz (1.2ms)" },
        ]);
      } else {
        writeLines([
          { kind: "out", text: "NAMES              STATUS" },
          { kind: "ok", text: machineId === "homelab" ? "netbird-peer       Up 47 days (healthy)" : "billing-api        Up 14 days (healthy)" },
          { kind: "ok", text: machineId === "homelab" ? "metrodeck-daemon   Up 12 days (healthy)" : "worker-queue       Up 14 days (healthy)" },
        ]);
      }
      return { lines: out, clear: false };
    }

    if (cmd === "nvidia-smi") {
      if (machineId !== "render-farm") {
        out.push({ kind: "out", text: `No NVIDIA GPU attached on ${spec.host} (try render-farm)` });
      } else {
        writeLines([
          { kind: "sky", text: "NVIDIA L4 24GB  |  Temp: 41C  |  VRAM: 4.2GiB / 24GiB  |  Util: 18%" },
        ]);
      }
      return { lines: out, clear: false };
    }

    if (cmd === "tmux") {
      writeLines([
        { kind: "ok", text: "invoice-sync: 2 windows (attached · claude-sonnet-4-6)" },
        { kind: "out", text: "billing-guard: 1 windows (detached · gemini-2.5-pro)" },
      ]);
      return { lines: out, clear: false };
    }

    if (cmd === "git") {
      const sub = (rest[0] || "status").toLowerCase();
      if (sub === "log") {
        writeLines([
          { kind: "sky", text: "a94f1c2 (HEAD -> feat/invoice-sync) Guard invoice retries with idempotency ledger" },
          { kind: "out", text: "31d08e4 Draft Q4 invoice #1042 payload for XYZ Corp" },
        ]);
      } else if (sub === "branch") {
        writeLines([
          { kind: "ok", text: "* feat/invoice-sync" },
          { kind: "out", text: "  main" },
        ]);
      } else if (sub === "diff") {
        writeLines([
          { kind: "out", text: "diff --git a/crates/billing/src/invoice.rs b/crates/billing/src/invoice.rs" },
          { kind: "deny", text: "- pub fn send_invoice(id: &str) -> Result<()>" },
          { kind: "ok", text: "+ pub fn send_invoice(id: &str, req_id: &str) -> Result<Ack>" },
        ]);
      } else {
        writeLines([
          { kind: "ok", text: "## feat/invoice-sync...origin/feat/invoice-sync" },
          { kind: "out", text: " M crates/billing/src/invoice.rs" },
          { kind: "sky", text: " ?? drafts/invoice-1042.json" },
        ]);
      }
      return { lines: out, clear: false };
    }

    if (cmd === "cargo") {
      const sub = (rest[0] || "test").toLowerCase();
      if (sub === "test") {
        writeLines([
          { kind: "out", text: "running 42 tests across contract-a-billing..." },
          { kind: "ok", text: "test result: ok. 42 passed; 0 failed; finished in 0.41s" },
        ]);
      } else {
        writeLines([{ kind: "ok", text: `Finished \`dev\` profile in 0.58s` }]);
      }
      return { lines: out, clear: false };
    }

    if (cmd === "curl") {
      writeLines([{ kind: "ok", text: `HTTP/2 200 OK · routed cleanly from ${spec.host} over private VPN` }]);
      return { lines: out, clear: false };
    }

    if (cmd === "ssh") {
      writeLines([{ kind: "sky", text: "No need to SSH manually — click any machine tab above to switch shells!" }]);
      return { lines: out, clear: false };
    }

    if (cmd === "sudo" || cmd === "su") {
      writeLines([{ kind: "warn", text: `${cmd}: elevated commands require 1-tap approval in MetroDeck Inbox` }]);
      return { lines: out, clear: false };
    }

    out.push({ kind: "deny", text: `bash: ${cmd}: command not found (try 'help')` });
    return { lines: out, clear: false };
  }

  return {
    exec,
    autocomplete,
    getPrompt,
    getHistory: () => cmdHistory,
  };
}
