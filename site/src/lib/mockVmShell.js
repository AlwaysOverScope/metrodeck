// Interactive in-memory Firecracker sandbox VM shell for the landing page preview.
// Supports inline navigation, virtual filesystem mutations, git/cargo/lockctl, and egress blocks.

function createInitialFs() {
  return {
    type: "dir",
    children: {
      home: {
        type: "dir",
        children: {
          agent: {
            type: "dir",
            children: {
              ".claude": {
                type: "dir",
                children: {
                  "settings.json": {
                    type: "file",
                    content: `{\n  "profile": "sandbox-isolated",\n  "host_credentials_mounted": false,\n  "egress": "deny"\n}`,
                  },
                },
              },
              "contract-a": {
                type: "dir",
                children: {
                  "Cargo.toml": {
                    type: "file",
                    content: `[package]\nname = "contract-a-billing"\nversion = "0.4.2"\nedition = "2021"\n\n[dependencies]\nuuid = { version = "1", features = ["v7"] }\nserde = { version = "1", features = ["derive"] }`,
                  },
                  "README.md": {
                    type: "file",
                    content: `# Contract A — Invoice Sync\n\nIdempotent billing service running inside MetroDeck sandbox sb-41.\nAll outbound sends require host-side human approval.`,
                  },
                  ".gitignore": {
                    type: "file",
                    content: `/target\n*.tmp\n.env`,
                  },
                  drafts: {
                    type: "dir",
                    children: {
                      "invoice-1042.json": {
                        type: "file",
                        content: `{\n  "invoice_id": "INV-1042",\n  "client": "XYZ Corp",\n  "amount_usd": 4250,\n  "status": "draft_awaiting_host_approval"\n}`,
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
                                content: `use uuid::Uuid;\n\npub fn send_invoice(id: &str, cmd_id: Uuid) -> Result<Ack, Error> {\n    if let Some(hit) = self.ledger.get(cmd_id)? {\n        return Ok(hit);\n    }\n    self.host_gate.request_approval("invoice.send", id, cmd_id)\n}`,
                              },
                              "ledger.rs": {
                                type: "file",
                                content: `// SQLite WAL idempotency ledger keyed by UUIDv7 command_id\npub struct Ledger { /* ... */ }`,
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
            content: `127.0.0.1 localhost sb-41\n::1       localhost`,
          },
          "os-release": {
            type: "file",
            content: `NAME="MetroDeck Sandbox OS"\nRUNTIME="Firecracker microVM"\nNETWORK_POLICY="default-deny (zero direct internet)"`,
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
  "lockctl",
  "git",
  "cargo",
  "curl",
  "wget",
  "ping",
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

export function createMockVmShell() {
  const fsRoot = createInitialFs();
  let cwd = "/home/agent/contract-a";
  let prevCwd = cwd;
  const cmdHistory = [];

  function normalizePath(rawPath) {
    if (!rawPath || rawPath === "~") return "/home/agent";
    let p = rawPath;
    if (p.startsWith("~/")) p = "/home/agent/" + p.slice(2);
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
    if (cwd === "/home/agent") return "~";
    if (cwd.startsWith("/home/agent/")) return "~/" + cwd.slice("/home/agent/".length);
    return cwd;
  }

  function listTree(node, prefix = "", out = []) {
    const entries = Object.entries(node.children || {})
      .filter(([k]) => !k.startsWith("."))
      .sort(([a, na], [b, nb]) => (na.type === nb.type ? a.localeCompare(b) : na.type === "dir" ? -1 : 1));
    entries.forEach(([name, child], idx) => {
      const last = idx === entries.length - 1;
      const branch = last ? "└── " : "├── ";
      out.push({ cls: child.type === "dir" ? "t-sky" : "t-dim", text: `${prefix}${branch}${name}${child.type === "dir" ? "/" : ""}` });
      if (child.type === "dir") {
        listTree(child, prefix + (last ? "    " : "│   "), out);
      }
    });
    return out;
  }

  function walkFiles(node, basePath, out = []) {
    for (const [name, child] of Object.entries(node.children || {})) {
      const p = basePath === "." ? name : `${basePath}/${name}`;
      if (child.type === "dir") {
        out.push({ path: p, node: child });
        walkFiles(child, p, out);
      } else {
        out.push({ path: p, node: child });
      }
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

  function exec(rawInput, context = {}) {
    const trimmed = (rawInput || "").trim();
    if (!trimmed) return { lines: [], clear: false, toast: null };

    cmdHistory.push(trimmed);

    // Support basic stdout redirection: echo "text" > file  or  >> file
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
    let toast = null;

    const writeLines = (lines) => {
      if (redirectMode && redirectTarget) {
        const abs = normalizePath(redirectTarget);
        const { parent, name } = getParent(abs);
        if (!parent || parent.type !== "dir" || !name) {
          out.push({ cls: "t-deny", text: `sh: cannot create ${redirectTarget}: No such directory` });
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

    if (cmd === "clear") {
      return { lines: [], clear: true, toast: null };
    }

    if (cmd === "help") {
      writeLines([
        { cls: "t-sky", text: "MetroDeck Sandbox Shell (sb-41 · Firecracker microVM)" },
        { cls: "t-dim", text: "files:   ls [-la], cd, pwd, cat, tree, find, grep, touch, mkdir, rm, echo" },
        { cls: "t-dim", text: "dev:     git status|diff|log|branch, cargo test|check" },
        { cls: "t-dim", text: "sandbox: lockctl status|policy, env, ps, free, df, ip, neofetch" },
        { cls: "t-warn", text: "try:     curl google.com, sudo whoami, cat ~/.ssh/id_rsa" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "pwd") {
      writeLines([{ cls: "t-dim", text: cwd }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "whoami") {
      writeLines([{ cls: "t-dim", text: "agent" }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "id") {
      writeLines([{ cls: "t-dim", text: "uid=1000(agent) gid=1000(sandbox) groups=1000(sandbox)" }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "hostname") {
      writeLines([{ cls: "t-dim", text: "sb-41" }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "uname") {
      const all = rest.includes("-a");
      writeLines([
        {
          cls: "t-dim",
          text: all ? "Linux sb-41 6.8.12-firecracker #1 SMP PREEMPT_DYNAMIC x86_64 GNU/Linux" : "Linux",
        },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "uptime") {
      writeLines([{ cls: "t-dim", text: "up 2h 14m,  1 user,  load average: 0.12, 0.08, 0.04" }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "date") {
      writeLines([{ cls: "t-dim", text: new Date().toUTCString() }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "free") {
      writeLines([
        { cls: "t-dim", text: "               total        used        free      available" },
        { cls: "t-dim", text: "Mem:           512Mi       118Mi       346Mi          394Mi" },
        { cls: "t-dim", text: "Swap:            0Bi         0Bi         0Bi" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "df") {
      writeLines([
        { cls: "t-dim", text: "Filesystem      Size  Used Avail Use% Mounted on" },
        { cls: "t-dim", text: "/dev/vda        4.0G  612M  3.4G  15% / (ro-base + overlay)" },
        { cls: "t-dim", text: "virtiofs:work    20G  1.2G   19G   6% /home/agent/contract-a" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "ps") {
      writeLines([
        { cls: "t-dim", text: "  PID USER     STAT  COMMAND" },
        { cls: "t-dim", text: "    1 root     Ss    /sbin/lock-init --egress=deny" },
        { cls: "t-dim", text: "   18 agent    Sl    agy-worker --project contract-a" },
        { cls: "t-dim", text: "   24 agent    Sl    claude-worker --isolated-profile" },
        { cls: "t-dim", text: "   41 agent    Rs+   /bin/sh" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "env") {
      writeLines([
        { cls: "t-dim", text: "USER=agent" },
        { cls: "t-dim", text: "HOME=/home/agent" },
        { cls: "t-dim", text: "SANDBOX_ID=sb-41" },
        { cls: "t-dim", text: "SANDBOX_RUNTIME=firecracker" },
        { cls: "t-ok", text: "METRODECK_EGRESS=deny" },
        { cls: "t-ok", text: "HOST_SECRETS_MOUNTED=false" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "ip" || cmd === "ifconfig") {
      writeLines([
        { cls: "t-dim", text: "1: lo: <LOOPBACK,UP> inet 127.0.0.1/8 scope host lo" },
        { cls: "t-warn", text: "2: vsock0: <HOST-BRIDGE-ONLY> policy=default-deny (no internet route)" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "history") {
      writeLines(cmdHistory.map((h, i) => ({ cls: "t-dim", text: `  ${i + 1}  ${h}` })));
      return { lines: out, clear: false, toast };
    }

    if (cmd === "neofetch" || cmd === "fastfetch") {
      writeLines([
        { cls: "t-sky", text: "   ◉───◉    agent@sb-41" },
        { cls: "t-sky", text: "   │ ◉ │    OS: MetroDeck Sandbox OS (Firecracker)" },
        { cls: "t-ok", text: "   ◉───◉    Network: zero direct internet (vsock bridge)" },
        { cls: "t-dim", text: "            Memory: 118MiB / 512MiB · Workspace: contract-a" },
      ]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "echo") {
      writeLines([{ cls: "t-dim", text: rest.join(" ") }]);
      return { lines: out, clear: false, toast };
    }

    const isDemoSystemPath = (absPath) =>
      /^\/(etc\/.+|var|usr|proc|sys|dev|tmp|root|opt|bin|sbin|lib|lib64|boot|srv|mnt|run)(\/|$)/.test(
        absPath
      );

    if (cmd === "cd") {
      const target = rest[0] || "~";
      const next = target === "-" ? prevCwd : normalizePath(target);
      const node = getNode(next);
      if (!node) {
        if (isDemoSystemPath(next)) {
          out.push({
            cls: "t-warn",
            text: `cd: ${target}: Sadly this is just a demo, not a real VM`,
          });
        } else {
          out.push({ cls: "t-deny", text: `cd: ${target}: No such file or directory` });
        }
      } else if (node.type !== "dir") {
        out.push({ cls: "t-deny", text: `cd: ${target}: Not a directory` });
      } else {
        prevCwd = cwd;
        cwd = next;
      }
      return { lines: out, clear: false, toast };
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
          out.push({
            cls: "t-warn",
            text: `ls: ${pathArg}: Sadly this is just a demo, not a real VM`,
          });
        } else {
          out.push({ cls: "t-deny", text: `ls: cannot access '${pathArg}': No such file or directory` });
        }
        return { lines: out, clear: false, toast };
      }
      if (node.type === "file") {
        writeLines([{ cls: "t-dim", text: pathArg }]);
        return { lines: out, clear: false, toast };
      }
      const entries = Object.entries(node.children)
        .filter(([name]) => showAll || !name.startsWith("."))
        .sort(([a, na], [b, nb]) => (na.type === nb.type ? a.localeCompare(b) : na.type === "dir" ? -1 : 1));
      if (longFmt) {
        const rows = entries.map(([name, child]) => {
          const isDir = child.type === "dir";
          const perms = isDir ? "drwxr-xr-x" : "-rw-r--r--";
          const size = isDir ? "4096" : String((child.content || "").length).padStart(4, " ");
          return {
            cls: isDir ? "t-sky" : "t-dim",
            text: `${perms}  1 agent sandbox ${size}  ${name}${isDir ? "/" : ""}`,
          };
        });
        writeLines(rows.length ? rows : [{ cls: "t-dim", text: "(empty)" }]);
      } else {
        const line = entries.map(([name, child]) => (child.type === "dir" ? `${name}/` : name)).join("   ");
        writeLines([{ cls: "t-dim", text: line || "(empty)" }]);
      }
      return { lines: out, clear: false, toast };
    }

    if (cmd === "tree") {
      const pathArg = rest[0];
      const abs = pathArg ? normalizePath(pathArg) : cwd;
      const node = getNode(abs);
      if (!node || node.type !== "dir") {
        out.push({ cls: "t-deny", text: `tree: '${pathArg || "."}' not a directory` });
        return { lines: out, clear: false, toast };
      }
      writeLines([{ cls: "t-sky", text: pathArg || "." }, ...listTree(node)]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "find") {
      const pathArg = rest.find((a) => !a.startsWith("-")) || ".";
      const abs = normalizePath(pathArg);
      const node = getNode(abs);
      if (!node || node.type !== "dir") {
        out.push({ cls: "t-deny", text: `find: '${pathArg}': No such directory` });
        return { lines: out, clear: false, toast };
      }
      const found = walkFiles(node, pathArg === "." ? "." : pathArg);
      writeLines(found.map((f) => ({ cls: f.node.type === "dir" ? "t-sky" : "t-dim", text: f.path })));
      return { lines: out, clear: false, toast };
    }

    if (cmd === "cat" || cmd === "head") {
      const target = rest.find((a) => !a.startsWith("-"));
      if (!target) {
        out.push({ cls: "t-deny", text: `${cmd}: missing file operand` });
        return { lines: out, clear: false, toast };
      }
      if (/(\.ssh|\.aws|\.env|shadow|credentials|stripe|id_rsa)/i.test(target)) {
        out.push({ cls: "t-deny", text: `${cmd}: ${target}: permission denied (host secrets never enter sandbox)` });
        return { lines: out, clear: false, toast: ["Secret access blocked", "warn"] };
      }
      const abs = normalizePath(target);
      const node = getNode(abs);
      if (!node) {
        out.push({ cls: "t-deny", text: `${cmd}: ${target}: No such file or directory` });
        return { lines: out, clear: false, toast };
      }
      if (node.type === "dir") {
        out.push({ cls: "t-deny", text: `${cmd}: ${target}: Is a directory` });
        return { lines: out, clear: false, toast };
      }
      const contentLines = (node.content || "").split("\n");
      const sliced = cmd === "head" ? contentLines.slice(0, 5) : contentLines;
      writeLines(sliced.map((line) => ({ cls: "t-dim", text: line })));
      return { lines: out, clear: false, toast };
    }

    if (cmd === "wc") {
      const target = rest.find((a) => !a.startsWith("-"));
      const node = target ? getNode(normalizePath(target)) : null;
      if (!node || node.type !== "file") {
        out.push({ cls: "t-deny", text: `wc: ${target || ""}: No such file` });
        return { lines: out, clear: false, toast };
      }
      const lines = node.content ? node.content.split("\n").length : 0;
      const words = node.content ? node.content.trim().split(/\s+/).filter(Boolean).length : 0;
      writeLines([{ cls: "t-dim", text: `  ${lines}  ${words}  ${node.content.length} ${target}` }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "grep") {
      const pattern = rest[0];
      if (!pattern) {
        out.push({ cls: "t-deny", text: "usage: grep <pattern> [file]" });
        return { lines: out, clear: false, toast };
      }
      const fileArg = rest[1];
      const matches = [];
      if (fileArg) {
        const node = getNode(normalizePath(fileArg));
        if (!node || node.type !== "file") {
          out.push({ cls: "t-deny", text: `grep: ${fileArg}: No such file` });
          return { lines: out, clear: false, toast };
        }
        node.content.split("\n").forEach((line, idx) => {
          if (line.toLowerCase().includes(pattern.toLowerCase())) {
            matches.push({ cls: "t-ok", text: `${fileArg}:${idx + 1}: ${line}` });
          }
        });
      } else {
        const dirNode = getNode(cwd);
        for (const item of walkFiles(dirNode, ".")) {
          if (item.node.type !== "file") continue;
          item.node.content.split("\n").forEach((line, idx) => {
            if (line.toLowerCase().includes(pattern.toLowerCase())) {
              matches.push({ cls: "t-ok", text: `${item.path}:${idx + 1}: ${line}` });
            }
          });
        }
      }
      writeLines(matches.length ? matches.slice(0, 10) : [{ cls: "t-dim", text: "(no matches)" }]);
      return { lines: out, clear: false, toast };
    }

    if (cmd === "touch") {
      const target = rest[0];
      if (!target) {
        out.push({ cls: "t-deny", text: "touch: missing file operand" });
        return { lines: out, clear: false, toast };
      }
      const abs = normalizePath(target);
      const { parent, name } = getParent(abs);
      if (!parent || parent.type !== "dir" || !name) {
        out.push({ cls: "t-deny", text: `touch: cannot touch '${target}': No such directory` });
        return { lines: out, clear: false, toast };
      }
      if (!parent.children[name]) {
        parent.children[name] = { type: "file", content: "" };
      }
      return { lines: out, clear: false, toast };
    }

    if (cmd === "mkdir") {
      const target = rest.find((a) => !a.startsWith("-"));
      if (!target) {
        out.push({ cls: "t-deny", text: "mkdir: missing operand" });
        return { lines: out, clear: false, toast };
      }
      const abs = normalizePath(target);
      const { parent, name } = getParent(abs);
      if (!parent || parent.type !== "dir" || !name) {
        out.push({ cls: "t-deny", text: `mkdir: cannot create '${target}': No such directory` });
        return { lines: out, clear: false, toast };
      }
      if (parent.children[name]) {
        out.push({ cls: "t-deny", text: `mkdir: '${target}': File exists` });
      } else {
        parent.children[name] = { type: "dir", children: {} };
      }
      return { lines: out, clear: false, toast };
    }

    if (cmd === "rm") {
      const target = rest.find((a) => !a.startsWith("-"));
      if (!target) {
        out.push({ cls: "t-deny", text: "rm: missing operand" });
        return { lines: out, clear: false, toast };
      }
      const abs = normalizePath(target);
      if (abs === "/" || abs === "/home" || abs === "/home/agent" || abs === "/etc") {
        out.push({ cls: "t-deny", text: `rm: refused — read-only rootfs in Firecracker microVM` });
        return { lines: out, clear: false, toast: ["Rootfs protected", "warn"] };
      }
      const { parent, name } = getParent(abs);
      if (!parent || !parent.children[name]) {
        out.push({ cls: "t-deny", text: `rm: cannot remove '${target}': No such file or directory` });
      } else {
        delete parent.children[name];
      }
      return { lines: out, clear: false, toast };
    }

    if (cmd === "lockctl") {
      const sub = (rest[0] || "status").toLowerCase();
      if (sub === "policy") {
        writeLines([
          { cls: "t-sky", text: "policy engine: fail-closed (default deny)" },
          { cls: "t-ok", text: "  allow  workspace.read, workspace.write, invoice.create_draft" },
          { cls: "t-deny", text: "  deny   net.egress, host.secrets, invoice.send (host approval)" },
        ]);
      } else {
        writeLines([
          { cls: "t-ok", text: "sandbox sb-41 · firecracker · zero direct internet" },
          { cls: "t-dim", text: "profile: isolated · memory: 118/512 MiB · vsock: connected" },
        ]);
      }
      return { lines: out, clear: false, toast };
    }

    if (cmd === "git") {
      const sub = (rest[0] || "status").toLowerCase();
      if (sub === "branch") {
        writeLines([
          { cls: "t-ok", text: "* feat/invoice-sync" },
          { cls: "t-dim", text: "  main" },
        ]);
      } else if (sub === "log") {
        writeLines([
          { cls: "t-sky", text: "a94f1c2 (HEAD -> feat/invoice-sync) Guard invoice retries with UUIDv7 ledger" },
          { cls: "t-dim", text: "31d08e4 Draft Q4 invoice #1042 payload for XYZ Corp" },
        ]);
      } else if (sub === "diff") {
        writeLines([
          { cls: "t-dim", text: "diff --git a/crates/billing/src/invoice.rs b/crates/billing/src/invoice.rs" },
          { cls: "t-deny", text: "- pub fn send_invoice(id: &str) -> Result<()>" },
          { cls: "t-ok", text: "+ pub fn send_invoice(id: &str, cmd_id: Uuid) -> Result<Ack>" },
          { cls: "t-ok", text: "+     if let Some(hit) = self.ledger.get(cmd_id)? { return Ok(hit); }" },
        ]);
      } else if (sub === "push") {
        out.push({ cls: "t-deny", text: "git push blocked in sandbox — open PR from Code & PRs on trusted host" });
        toast = ["Push gated by host", "warn"];
      } else {
        writeLines([
          { cls: "t-dim", text: `On branch feat/invoice-sync${context.prApproved ? " (PR #48 open)" : ""}` },
          { cls: "t-ok", text: "  modified:   crates/billing/src/invoice.rs" },
          { cls: "t-sky", text: "  untracked:  drafts/invoice-1042.json" },
        ]);
      }
      return { lines: out, clear: false, toast };
    }

    if (cmd === "cargo") {
      const sub = (rest[0] || "test").toLowerCase();
      if (sub === "test") {
        writeLines([
          { cls: "t-dim", text: "running 42 tests across contract-a-billing..." },
          { cls: "t-ok", text: "test result: ok. 42 passed; 0 failed; 0 ignored; finished in 0.38s" },
        ]);
        toast = ["42 tests passed", "ok"];
      } else if (sub === "check" || sub === "build") {
        writeLines([
          { cls: "t-ok", text: `Finished \`dev\` profile [unoptimized + debuginfo] in 0.62s` },
        ]);
      } else {
        writeLines([{ cls: "t-dim", text: `cargo ${sub}: ok (exit 0)` }]);
      }
      return { lines: out, clear: false, toast };
    }

    if (["curl", "wget", "ping", "ssh", "nc", "ncat", "apt", "apt-get", "npm", "pip"].includes(cmd)) {
      out.push({ cls: "t-deny", text: `${cmd}: network unreachable (lock-ai: zero direct internet)` });
      return { lines: out, clear: false, toast: ["Egress blocked", "warn"] };
    }

    if (cmd === "sudo" || cmd === "su") {
      out.push({ cls: "t-deny", text: `${cmd}: disabled inside lock-ai sandbox (least-privilege mode)` });
      return { lines: out, clear: false, toast: ["Privilege escalation blocked", "warn"] };
    }

    out.push({ cls: "t-deny", text: `sh: ${cmd}: command not found (try 'help')` });
    return { lines: out, clear: false, toast };
  }

  return {
    exec,
    autocomplete,
    formatPromptPath,
    getHistory: () => cmdHistory,
  };
}
