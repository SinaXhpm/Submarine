import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import {
  RefreshCw, AlertTriangle, Loader2, Server, Network as NetIcon,
  Cog, Cpu, MemoryStick, HardDrive, Clock, Activity, Wifi,
  AlertCircle, Search, ShieldAlert, Plug, Play, Square, RotateCw, Box,
  Shield, Globe,
} from "lucide-react";
import DockerTab from "./DockerTab";
import { ScrollableTabs } from "./ScrollableTabs";
import { useConfirm } from "../ui/confirm";
import CopyValue from "./CopyValue";
import { usePageShown } from "../hooks/usePageShown";
import { t, tk, tn, tx, useT } from "../i18n";

// A service action's result as a whole line per action, so a translation
// needn't put the English command word into its own sentence.
const SERVICE_OK: Record<string, string> = { start: tk("start succeeded"), stop: tk("stop succeeded"), restart: tk("restart succeeded") };
const SERVICE_OK_SUDO: Record<string, string> = {
  start: tk("start succeeded (via sudo)"), stop: tk("stop succeeded (via sudo)"), restart: tk("restart succeeded (via sudo)"),
};
const SERVICE_FAILED_EXIT: Record<string, string> = {
  start: tk("start failed (exit {code})"), stop: tk("stop failed (exit {code})"), restart: tk("restart failed (exit {code})"),
};
const SERVICE_FAILED: Record<string, string> = { start: tk("start failed"), stop: tk("stop failed"), restart: tk("restart failed") };

interface InfoPanelProps {
  sessionId: string;
  disabled?: boolean;
  // True only while the Info panel is the visible tool of the session in
  // front. SessionView keeps the panel MOUNTED (hidden via CSS) across tool
  // switches to preserve cached probe results, and other sessions stay mounted
  // behind the one shown, so without this flag a tab's fetch — and especially
  // the Processes tab's auto-refresh timer — would keep hitting the server
  // over SSH even while the user is looking at the terminal or another
  // server. We gate all fetching on it: nothing probes unless the panel is
  // actually on screen.
  visible?: boolean;
  // Called when the user wants to open a `docker exec -it` terminal into a
  // specific container. SessionView spawns a new terminal tab with the
  // container exec command and switches focus to it. Optional because non-
  // SessionView consumers (e.g. tests, storybook) don't need to wire it.
  onOpenContainerTerminal?: (containerName: string, useSudo: boolean) => void;
}

interface SectionResult {
  data: string;
  truncated: boolean;
  exec_ms: number;
}

interface SystemctlResult {
  success: boolean;
  exit_code: number;
  stdout: string;
  stderr: string;
  used_sudo: boolean;
}

type SubTab = "overview" | "network" | "ports" | "processes" | "services" | "docker";
const TABS: { id: SubTab; label: string; icon: any }[] = [
  { id: "overview", label: tk("System"),  icon: Server },
  { id: "network",  label: tk("Network"), icon: NetIcon },
  { id: "ports",    label: tk("Ports"),   icon: Plug },
  { id: "processes", label: tk("Processes"), icon: Activity },
  { id: "services", label: tk("Services"), icon: Cog },
  { id: "docker",   label: tk("Docker"),  icon: Box },
];

// Visible caps. Servers with hundreds of veth/dummy interfaces (think a
// Docker host with 200 containers, each spawning a veth pair) would
// otherwise dump 400 cards into the DOM and tank scroll perf. Render the
// first slice and let the user expand if they really need them all.
const NIC_INITIAL_CAP = 20;

// ---------- formatters ----------

function formatBytes(n: number): string {
  if (!isFinite(n) || n <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB", "PB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < units.length - 1) { v /= 1024; i++; }
  return `${v.toFixed(v >= 100 ? 0 : v >= 10 ? 1 : 2)} ${units[i]}`;
}

// What a line of a server's answer is read up to. The patterns below look for
// one thing after another, which on an endless line would hold up the window.
const LINE_READ = 1000;

function parseUptime(answer: string): string {
  if (!answer) return "—";
  const line = answer.slice(0, LINE_READ);
  const m = line.match(/up\s+(.+?),\s+\d+\s+user/);
  if (m) return m[1].trim();
  const m2 = line.match(/up\s+(.+?),\s+load/);
  if (m2) return m2[1].trim();
  return line.trim();
}

// ---------- OVERVIEW ----------

function parseFreeBytes(out: string): { totalMem: number; usedMem: number; totalSwap: number; usedSwap: number } | null {
  const lines = out.split(/\r?\n/);
  let totalMem = 0, usedMem = 0, totalSwap = 0, usedSwap = 0;
  let ok = false;
  for (const l of lines) {
    const parts = l.trim().split(/\s+/);
    if (parts[0] === "Mem:" && parts.length >= 3) {
      totalMem = parseInt(parts[1], 10) || 0;
      usedMem = parseInt(parts[2], 10) || 0;
      if (parts.length >= 7) {
        const avail = parseInt(parts[6], 10) || 0;
        if (avail > 0) usedMem = totalMem - avail;
      }
      ok = true;
    } else if (parts[0] === "Swap:" && parts.length >= 3) {
      totalSwap = parseInt(parts[1], 10) || 0;
      usedSwap = parseInt(parts[2], 10) || 0;
    }
  }
  return ok ? { totalMem, usedMem, totalSwap, usedSwap } : null;
}

type MemInfo = { totalMem: number; usedMem: number; totalSwap: number; usedSwap: number } | null;

// /proc/meminfo (universal): kB -> bytes. used = MemTotal - MemAvailable, with a
// pre-3.14-kernel fallback of MemTotal - MemFree - Buffers - Cached.
function parseMeminfo(out: string): MemInfo {
  const kv: Record<string, number> = {};
  for (const l of out.split(/\r?\n/)) {
    const m = l.match(/^(\w+):\s+(\d+)\s*kB/i);
    if (m) kv[m[1]] = parseInt(m[2], 10) * 1024;
  }
  if (!kv.MemTotal) return null;
  const totalMem = kv.MemTotal;
  const avail = kv.MemAvailable ?? (totalMem - (kv.MemFree || 0) - (kv.Buffers || 0) - (kv.Cached || 0));
  const totalSwap = kv.SwapTotal || 0;
  return {
    totalMem,
    usedMem: Math.max(0, totalMem - avail),
    totalSwap,
    usedSwap: Math.max(0, totalSwap - (kv.SwapFree || 0)),
  };
}
// Peel the `MEMFMT:<free-b|meminfo>` tag (probe line 1) and dispatch.
function parseMemSection(section: string): MemInfo {
  const nl = section.indexOf("\n");
  const tag = (nl >= 0 ? section.slice(0, nl) : section).trim();
  const body = nl >= 0 ? section.slice(nl + 1) : "";
  if (tag === "MEMFMT:meminfo") return parseMeminfo(body);
  if (tag === "MEMFMT:free-b") return parseFreeBytes(body);
  return parseFreeBytes(section); // untagged (older probe): raw `free -b`
}

interface DiskRow { device: string; fsType: string; size: number; used: number; avail: number; mount: string; }
function parseDfPT(out: string): DiskRow[] {
  const lines = out.split(/\r?\n/).filter(Boolean);
  if (lines.length < 2) return [];
  const rows: DiskRow[] = [];
  for (let i = 1; i < lines.length; i++) {
    const parts = lines[i].trim().split(/\s+/);
    if (parts.length < 7) continue;
    const fsType = parts[1];
    if (["tmpfs", "devtmpfs", "squashfs", "overlay", "proc", "sysfs", "cgroup", "cgroup2", "ramfs", "autofs"].includes(fsType)) continue;
    rows.push({
      device: parts[0],
      fsType,
      size: (parseInt(parts[2], 10) || 0) * 1024,
      used: (parseInt(parts[3], 10) || 0) * 1024,
      avail: (parseInt(parts[4], 10) || 0) * 1024,
      mount: parts.slice(6).join(" "),
    });
  }
  return rows;
}

// df with NO type column (busybox): Filesystem 1024-blocks Used Available Capacity Mounted-on.
function parseDfP(out: string): DiskRow[] {
  const lines = out.split(/\r?\n/).filter(Boolean);
  if (lines.length < 2) return [];
  const rows: DiskRow[] = [];
  for (let i = 1; i < lines.length; i++) {
    const parts = lines[i].trim().split(/\s+/);
    if (parts.length < 6) continue;
    const device = parts[0];
    // No fsType column — skip pseudo-FS by device name instead.
    if (/^(tmpfs|devtmpfs|overlay|shm|udev|none|cgroup2?|proc|sysfs|ramfs|mqueue|hugetlbfs|squashfs|autofs)$/i.test(device)) continue;
    rows.push({
      device,
      fsType: "",
      size: (parseInt(parts[1], 10) || 0) * 1024,
      used: (parseInt(parts[2], 10) || 0) * 1024,
      avail: (parseInt(parts[3], 10) || 0) * 1024,
      mount: parts.slice(5).join(" "),
    });
  }
  return rows;
}
// Peel the `DFFMT:<pt|p>` tag (probe line 1) and dispatch.
function parseDiskSection(section: string): DiskRow[] {
  const nl = section.indexOf("\n");
  const tag = (nl >= 0 ? section.slice(0, nl) : section).trim();
  const body = nl >= 0 ? section.slice(nl + 1) : "";
  if (tag === "DFFMT:pt") return parseDfPT(body);
  if (tag === "DFFMT:p") return parseDfP(body);
  return parseDfPT(section); // untagged (older probe): raw `df -PT`
}

interface OverviewData {
  hostname: string; os: string; uname: string; uptime: string;
  mem: { totalMem: number; usedMem: number; totalSwap: number; usedSwap: number } | null;
  disks: DiskRow[]; cpuCount: number;
  load: { l1: number; l5: number; l15: number } | null;
}
function parseOverview(raw: string): OverviewData {
  // The script prints sep at the start too, so the first split chunk is empty.
  // We drop it and re-index from 1.
  const parts = raw.split("__SUB_INFO_OV_SEP__").map(s => s.trim());
  const get = (i: number) => parts[i] ?? "";
  const loadLine = get(8);
  let load: OverviewData["load"] = null;
  if (loadLine) {
    const p = loadLine.split(/\s+/);
    if (p.length >= 3) load = { l1: parseFloat(p[0]), l5: parseFloat(p[1]), l15: parseFloat(p[2]) };
  }
  return {
    hostname: get(1),
    os: get(2),
    uname: get(3),
    uptime: parseUptime(get(4)),
    mem: parseMemSection(get(5)),
    disks: parseDiskSection(get(6)),
    cpuCount: parseInt(get(7), 10) || 0,
    load,
  };
}

// ---------- NETWORK ----------

interface NicAddr { family: string; local: string; prefixlen: number; }
interface Nic { name: string; state: string; mac: string; mtu: number; addrs: NicAddr[]; }

// `ip -o link` reports loopback as UNKNOWN; treat UNKNOWN/UP as up.
function isNicUp(state: string): boolean {
  const s = (state || "").toUpperCase();
  return s === "UP" || s === "UNKNOWN";
}
// UP first (user asked), loopback anchored last, then by name.
function sortNics(nics: Nic[]): Nic[] {
  return nics.sort((a, b) => {
    const aUp = isNicUp(a.state) ? 0 : 1;
    const bUp = isNicUp(b.state) ? 0 : 1;
    if (aUp !== bUp) return aUp - bUp;
    const aLo = a.name === "lo" ? 1 : 0;
    const bLo = b.name === "lo" ? 1 : 0;
    if (aLo !== bLo) return aLo - bLo;
    return a.name.localeCompare(b.name);
  });
}
// Dotted-quad netmask (255.255.255.0) -> prefix length (24). ifconfig/route give
// masks, not prefixes.
function maskToPrefix(mask: string): number {
  if (!/^\d+\.\d+\.\d+\.\d+$/.test(mask)) return 0;
  return mask.split(".").reduce((acc, o) => acc + (((parseInt(o, 10) || 0).toString(2).match(/1/g) || []).length), 0);
}

// `ip -j` output is the server's to choose: a JSON field of the wrong type would
// reach React as a child and take the whole tab with it.
const textOf = (v: unknown): string => (typeof v === "string" ? v : "");
const numberOf = (v: unknown): number => (typeof v === "number" && Number.isFinite(v) ? v : 0);

// Tier 1 — `ip -j addr` JSON (iproute2 >= 4.13).
function parseNicsJson(raw: string): Nic[] {
  if (!raw) return [];
  try {
    const arr = JSON.parse(raw);
    if (!Array.isArray(arr)) return [];
    return sortNics(arr.map((n: any) => ({
      name: textOf(n.ifname) || "?",
      state: textOf(n.operstate) || (Array.isArray(n.flags) && n.flags.includes("UP") ? "UP" : "DOWN"),
      mac: textOf(n.address),
      mtu: numberOf(n.mtu),
      addrs: (Array.isArray(n.addr_info) ? n.addr_info : []).map((a: any) => ({
        family: textOf(a.family), local: textOf(a.local), prefixlen: numberOf(a.prefixlen),
      })),
    })));
  } catch { return []; }
}

// Tier 2 — `ip -o link show` + SUB delimiter + `ip -o addr show` (RHEL/CentOS 7,
// old Debian: has `ip` but not `-j`). Keyword-anchored: field order after `mtu`
// varies by kernel.
function parseNicsOneline(body: string): Nic[] {
  const [linkPart, addrPart] = body.split("__SUB_INFO_NET_SUB__");
  const byName = new Map<string, Nic>();
  for (const raw of (linkPart || "").split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    // "2: eth0: <BROADCAST,..> mtu 1500 .. state UP .. link/ether 52:54:.. brd ..",
    // and "3: eth0.5@eth0: ..". Only an @ ends the name early: were anything
    // to, a long line without a second colon would be tried at each length.
    const m = line.match(/^\d+:\s*([^:@\s]+)(?:@[^:]*)?:\s*(.*)$/);
    if (!m) continue;
    const name = m[1];
    const rest = m[2];
    const flags = (rest.match(/^<([^>]*)>/) || ["", ""])[1];
    const stateM = rest.match(/\bstate\s+(\S+)/);
    const state = stateM ? stateM[1] : (/\bUP\b/.test(flags) ? "UP" : "DOWN");
    const mtuM = rest.match(/\bmtu\s+(\d+)/);
    const macM = rest.match(/link\/\w+\s+([0-9a-fA-F:]{17})/);
    byName.set(name, { name, state, mac: macM ? macM[1] : "", mtu: mtuM ? parseInt(mtuM[1], 10) : 0, addrs: [] });
  }
  for (const raw of (addrPart || "").split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    // "2: eth0    inet 192.168.1.20/24 brd .. scope global eth0\  .."
    const p = line.split(/\s+/);
    if (p.length < 4) continue;
    const name = (p[1] || "").split("@")[0];
    const fam = p[2];
    if (fam !== "inet" && fam !== "inet6") continue;
    const [addr, prefix] = (p[3] || "").split("/");
    if (!addr) continue;
    let nic = byName.get(name);
    if (!nic) { nic = { name, state: "DOWN", mac: "", mtu: 0, addrs: [] }; byName.set(name, nic); }
    nic.addrs.push({ family: fam, local: addr, prefixlen: parseInt(prefix || "0", 10) || 0 });
  }
  return sortNics([...byName.values()]);
}

// Tier 3 — `ifconfig -a` (hosts without `ip` at all). Handles both the modern
// net-tools 2.x layout ("eth0: flags=..", "inet .. netmask ..", "ether ..") and
// the legacy 1.60 / busybox one ("eth0  Link encap:", "inet addr:.. Mask:..",
// "HWaddr .."). Best-effort — the two `ip` tiers already cover RHEL 7+.
function parseNicsIfconfig(body: string): Nic[] {
  const nics: Nic[] = [];
  let cur: Nic | null = null;
  for (const whole of body.split(/\r?\n/)) {
    const raw = whole.slice(0, LINE_READ);
    if (!raw.trim()) continue;
    if (!/^\s/.test(raw)) {
      const nameM = raw.match(/^([^\s:]+)/);
      cur = { name: nameM ? nameM[1] : "?", state: "DOWN", mac: "", mtu: 0, addrs: [] };
      nics.push(cur);
      const up = raw.toUpperCase();
      if (/\bUP\b/.test(up) || /\bRUNNING\b/.test(up)) cur.state = "UP";
      const mtuM = raw.match(/\bmtu\s+(\d+)/i) || raw.match(/\bMTU:(\d+)/i);
      if (mtuM) cur.mtu = parseInt(mtuM[1], 10) || 0;
      const hw = raw.match(/HWaddr\s+([0-9a-fA-F:]{17})/i);
      if (hw) cur.mac = hw[1];
      continue;
    }
    if (!cur) continue;
    const macM = raw.match(/\bether\s+([0-9a-fA-F:]{17})/i) || raw.match(/HWaddr\s+([0-9a-fA-F:]{17})/i);
    if (macM && !cur.mac) cur.mac = macM[1];
    const mtuM = raw.match(/\bMTU:(\d+)/i);
    if (mtuM && !cur.mtu) cur.mtu = parseInt(mtuM[1], 10) || 0;
    let m4 = raw.match(/\binet\s+(\d+\.\d+\.\d+\.\d+)\s+netmask\s+(\d+\.\d+\.\d+\.\d+)/i);
    if (!m4) m4 = raw.match(/inet addr:\s*(\d+\.\d+\.\d+\.\d+).*?Mask:\s*(\d+\.\d+\.\d+\.\d+)/i);
    if (m4) cur.addrs.push({ family: "inet", local: m4[1], prefixlen: maskToPrefix(m4[2]) });
    let m6 = raw.match(/\binet6\s+([0-9a-fA-F:]+)\s+prefixlen\s+(\d+)/i);
    if (!m6) m6 = raw.match(/inet6 addr:\s*([0-9a-fA-F:]+)\/(\d+)/i);
    if (m6) cur.addrs.push({ family: "inet6", local: m6[1], prefixlen: parseInt(m6[2], 10) || 0 });
  }
  return sortNics(nics);
}

// Peel the `ADDRFMT:<tier>` tag (probe line 1) and dispatch.
function parseNicsSection(section: string): Nic[] {
  const nl = section.indexOf("\n");
  const tag = (nl >= 0 ? section.slice(0, nl) : section).trim();
  const body = nl >= 0 ? section.slice(nl + 1) : "";
  switch (tag) {
    case "ADDRFMT:ip-json":    return parseNicsJson(body.trim());
    case "ADDRFMT:ip-oneline": return parseNicsOneline(body);
    case "ADDRFMT:ifconfig":   return parseNicsIfconfig(body);
    case "ADDRFMT:none":       return [];
    default:                   return section.trim().startsWith("[") ? parseNicsJson(section.trim()) : [];
  }
}

interface RouteRow { dst: string; via: string; dev: string; }
function parseRoutesJson(raw: string): RouteRow[] {
  if (!raw) return [];
  try {
    const arr = JSON.parse(raw);
    if (!Array.isArray(arr)) return [];
    return arr.map((r: any): RouteRow => ({ dst: textOf(r.dst) || "default", via: textOf(r.gateway), dev: textOf(r.dev) }));
  } catch { return []; }
}
// `ip -o route show`: "default via 192.168.1.1 dev eth0 proto dhcp .."
function parseRoutesOneline(body: string): RouteRow[] {
  const rows: RouteRow[] = [];
  for (const raw of body.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    const dst = line.split(/\s+/)[0] || "default";
    const via = (line.match(/\bvia\s+(\S+)/) || ["", ""])[1];
    const dev = (line.match(/\bdev\s+(\S+)/) || ["", ""])[1];
    rows.push({ dst, via, dev });
  }
  return rows;
}
// `route -n` / `netstat -rn`: Destination Gateway Genmask Flags Metric Ref Use Iface
function parseRoutesTable(body: string): RouteRow[] {
  const rows: RouteRow[] = [];
  for (const raw of body.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    if (/^Kernel/i.test(line) || /^Destination\b/i.test(line)) continue;
    const p = line.split(/\s+/);
    if (p.length < 8) continue;
    const [dest, gw, mask] = p;
    const dst = (dest === "0.0.0.0" && mask === "0.0.0.0") ? "default" : `${dest}/${maskToPrefix(mask)}`;
    rows.push({ dst, via: gw === "0.0.0.0" ? "" : gw, dev: p[7] });
  }
  return rows;
}
function parseRoutesSection(section: string): RouteRow[] {
  const nl = section.indexOf("\n");
  const tag = (nl >= 0 ? section.slice(0, nl) : section).trim();
  const body = nl >= 0 ? section.slice(nl + 1) : "";
  switch (tag) {
    case "ROUTEFMT:ip-json":    return parseRoutesJson(body.trim());
    case "ROUTEFMT:ip-oneline": return parseRoutesOneline(body);
    case "ROUTEFMT:route":
    case "ROUTEFMT:netstat":    return parseRoutesTable(body);
    case "ROUTEFMT:none":       return [];
    default:                    return section.trim().startsWith("[") ? parseRoutesJson(section.trim()) : [];
  }
}

// Firewall section. Engine prefix tells us which tool produced the rules and
// whether sudo was needed; `available=false` means we couldn't read the
// table at all (no tool installed, or both direct + sudo -n failed).
//
// The backend now emits a per-chain summary (not the full ruleset) so first
// paint stays under 2 KB even on hosts with thousands of rules. The full
// rules for a specific chain are pulled lazily via `ssh_iptables_chain` /
// `ssh_nft_chain` when the user expands one.
type FwEngine = "firewalld" | "ufw" | "iptables" | "nft" | "none";
// A firewalld zone summary (active zones only). `services`/`ports` are the
// allow-list the zone grants; `interfaces` are the NICs bound to it.
interface FwZone {
  name: string;
  isDefault: boolean;
  interfaces: string[];
  services: string[];
  ports: string[];
}
interface FwChainSummary {
  // Common
  name: string;
  count: number;
  // iptables: `table` is the netfilter table name (filter/nat/mangle/raw);
  //           `family` is unused (empty string); `policy` is ACCEPT/DROP/-.
  // nft:      `family` is ip/ip6/inet/…; `table` is the nft table name;
  //           `policy` holds the chain type (filter/nat/route) — reused so
  //           the FirewallCard render stays type-uniform.
  table: string;
  family: string;
  policy: string;
}
interface FirewallData {
  engine: FwEngine;
  usedSudo: boolean;
  available: boolean;
  denied: boolean;        // engine present but ruleset unreadable (perm denied)
  chains: FwChainSummary[];
  zones?: FwZone[];       // firewalld: active zones with their services/ports
  ufwText?: string;       // ufw: raw `ufw status verbose`, shown verbatim
}
function parseFirewall(section: string): FirewallData {
  const empty = (): FirewallData => ({ engine: "none", usedSudo: false, available: false, denied: false, chains: [] });
  const trimmed = section.trim();
  if (!trimmed) return empty();
  const nl = trimmed.indexOf("\n");
  const header = nl >= 0 ? trimmed.slice(0, nl).trim() : trimmed;
  const body = nl >= 0 ? trimmed.slice(nl + 1) : "";
  const m = header.match(/^FW:(.+)$/);
  if (!m) return empty();
  const tag = m[1];
  if (tag === "none") return empty();
  if (tag.endsWith("-denied")) {
    const eng = tag.startsWith("iptables") ? "iptables" : "nft";
    return { engine: eng, usedSudo: false, available: false, denied: true, chains: [] };
  }
  const usedSudo = tag.endsWith("-sudo");
  // firewalld: 'DEFAULT|<zone>' then per active zone ZONE|/SVC|/PORT| rows.
  if (tag.startsWith("firewalld")) {
    const zoneMap = new Map<string, FwZone>();
    let defaultZone = "";
    const ensure = (z: string): FwZone => {
      let zn = zoneMap.get(z);
      if (!zn) { zn = { name: z, isDefault: false, interfaces: [], services: [], ports: [] }; zoneMap.set(z, zn); }
      return zn;
    };
    for (const rawLine of body.split(/\r?\n/)) {
      const line = rawLine.trimEnd();
      if (!line) continue;
      const bar = line.indexOf("|");
      if (bar < 0) continue;
      const kind = line.slice(0, bar);
      const rest = line.slice(bar + 1);
      if (kind === "DEFAULT") { defaultZone = rest.trim(); continue; }
      const bar2 = rest.indexOf("|");
      const zname = (bar2 >= 0 ? rest.slice(0, bar2) : rest).trim();
      if (!zname) continue;
      const toks = (bar2 >= 0 ? rest.slice(bar2 + 1) : "").trim().split(/\s+/).filter(Boolean);
      const zn = ensure(zname);
      if (kind === "ZONE") zn.interfaces = toks;
      else if (kind === "SVC") zn.services = toks;
      else if (kind === "PORT") zn.ports = toks;
    }
    if (defaultZone) ensure(defaultZone).isDefault = true;
    // Default zone first, then alphabetical.
    const zones = Array.from(zoneMap.values()).sort((a, b) =>
      a.isDefault === b.isDefault ? a.name.localeCompare(b.name) : (a.isDefault ? -1 : 1));
    return { engine: "firewalld", usedSudo, available: true, denied: false, chains: [], zones };
  }
  // ufw: first body line is 'UFW|active'; the rest is the raw status text.
  if (tag.startsWith("ufw")) {
    const firstNl = body.indexOf("\n");
    const ufwText = firstNl >= 0 ? body.slice(firstNl + 1).trim() : "";
    return { engine: "ufw", usedSudo, available: true, denied: false, chains: [], ufwText };
  }
  const eng: FwEngine = tag.startsWith("iptables") ? "iptables" : "nft";
  const chains: FwChainSummary[] = [];
  for (const rawLine of body.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const parts = line.split("|");
    if (eng === "iptables") {
      // table|chain|policy|count
      if (parts.length < 4) continue;
      const [table, name, policy, countStr] = parts;
      const count = parseInt(countStr, 10);
      if (!name || !Number.isFinite(count)) continue;
      chains.push({ name, count, table, family: "", policy });
    } else {
      // family|table|chain|type|count
      if (parts.length < 5) continue;
      const [family, table, name, type, countStr] = parts;
      const count = parseInt(countStr, 10);
      if (!name || !Number.isFinite(count)) continue;
      chains.push({ name, count, table, family, policy: type });
    }
  }
  return { engine: eng, usedSudo, available: true, denied: false, chains };
}

// DNS resolvers, extracted from the section [4] blob (resolvectl / resolv.conf).
// `servers` are the distinct configured resolvers; `stub` flags that the
// systemd-resolved 127.0.0.53 loopback stub was present (real upstreams, when
// resolvectl surfaced them, are listed instead of the stub). Another loopback
// resolver is a server of its own, listed as it is: OpenWrt's dnsmasq at
// 127.0.0.1 and ::1, or a local unbound.
interface DnsData { servers: string[]; stub: boolean; }
const isResolvedStub = (ip: string) => ip === "127.0.0.53" || ip === "127.0.0.54";
function parseDns(section: string): DnsData {
  const trimmed = section.trim();
  if (!trimmed) return { servers: [], stub: false };
  const nl = trimmed.indexOf("\n");
  const header = nl >= 0 ? trimmed.slice(0, nl).trim() : trimmed;
  if (!/^DNSFMT:/.test(header)) return { servers: [], stub: false };
  const body = nl >= 0 ? trimmed.slice(nl + 1) : "";
  // Token-based extraction: split each line into whitespace/comma fields and
  // test each whole token as an IP. This is robust against resolvectl's link
  // labels (`Link 2 (eth0): …`) and, crucially, compressed IPv6 (`::`) which a
  // loose global-scan regex mangles. IPv6 zone ids (`fe80::1%eth0`) are stripped.
  const isV4 = (t: string) => /^(?:\d{1,3}\.){3}\d{1,3}$/.test(t);
  const isV6 = (t: string) =>
    /^(?:[0-9a-fA-F]{0,4}:){1,7}[0-9a-fA-F]{0,4}$/.test(t) &&
    !/:::/.test(t) &&
    (t.includes("::") || (t.match(/:/g) || []).length >= 2);
  const seen = new Set<string>();
  const real: string[] = [];
  let stub = false;
  for (const line of body.split(/\r?\n/)) {
    for (let tok of line.split(/[\s,]+/)) {
      if (tok.length > 100) continue; // longer than any address
      tok = tok.replace(/[.,;]+$/, "").split("%")[0];
      if (!isV4(tok) && !isV6(tok)) continue;
      if (isResolvedStub(tok)) { stub = true; continue; }
      if (seen.has(tok)) continue;
      seen.add(tok);
      real.push(tok);
    }
  }
  // Only the systemd-resolved stub surfaced (resolvectl unavailable) — show it
  // rather than an empty card so the user knows resolution goes through it.
  if (real.length === 0 && stub) return { servers: ["127.0.0.53"], stub: true };
  return { servers: real, stub };
}

interface NetworkData { nics: Nic[]; routes: RouteRow[]; firewall: FirewallData; dns: DnsData; }
function parseNetwork(raw: string): NetworkData {
  const parts = raw.split("__SUB_INFO_NET_SEP__").map(s => s.trim());
  return {
    nics: parseNicsSection(parts[1] ?? ""),
    routes: parseRoutesSection(parts[2] ?? ""),
    firewall: parseFirewall(parts[3] ?? ""),
    dns: parseDns(parts[4] ?? ""),
  };
}

// ---------- PORTS ----------

interface PortRow {
  proto: string;       // tcp | udp
  state: string;       // LISTEN | UNCONN | ...
  localAddr: string;
  localPort: string;
  process: string;     // best-effort program name
  pid: string;
  hidden: boolean;     // true if process column was empty due to permissions
}

// Detect the engine line printed by the probe so we can pick the right parser.
function detectPortsEngine(raw: string): { engine: "ss" | "netstat" | "none" | "unknown"; body: string } {
  const m = raw.match(/^ENGINE:(ss|netstat|none)\s*\n?([\s\S]*)/);
  if (m) return { engine: m[1] as "ss" | "netstat" | "none", body: m[2] };
  return { engine: "unknown", body: raw };
}

function parsePortsSs(body: string): PortRow[] {
  // `ss -tulnpH` columns:
  // Netid State Recv-Q Send-Q LocalAddress:Port PeerAddress:Port Process
  // e.g. `tcp LISTEN 0 128 0.0.0.0:22 0.0.0.0:* users:(("sshd",pid=1234,fd=3))`
  const rows: PortRow[] = [];
  for (const line of body.split(/\r?\n/)) {
    const t = line.trim();
    if (!t) continue;
    // Header row — present now that the probe dropped `-H` (RHEL/CentOS 7's ss
    // lacks that flag). Skip it.
    if (/^(Netid|State|Recv-Q)\b/.test(t)) continue;
    const parts = t.split(/\s+/);
    if (parts.length < 5) continue;
    const proto = parts[0];
    if (!/^(tcp|udp)/i.test(proto)) continue;
    const state = parts[1] || "";
    const local = parts[4] || "";
    const procField = parts.slice(6).join(" ") || "";
    const userMatch = procField.match(/users:\(\(("([^"]+)"),pid=(\d+)/);
    const altMatch = userMatch || procField.match(/"([^"]+)",pid=(\d+)/);
    const proc = userMatch ? userMatch[2] : (altMatch ? altMatch[1] : "");
    const pid = userMatch ? userMatch[3] : (altMatch ? altMatch[2] : "");
    const sep = local.lastIndexOf(":");
    const addr = sep > 0 ? local.slice(0, sep) : local;
    const port = sep > 0 ? local.slice(sep + 1) : "";
    rows.push({
      proto: proto.toLowerCase(),
      state,
      localAddr: addr,
      localPort: port,
      process: proc,
      pid,
      hidden: !proc,
    });
  }
  return rows;
}

// `127.0.0.1:8080` in a Linux listing; a BSD or macOS netstat puts the port
// after a dot instead (`*.22`, `127.0.0.1.8080`, `::1.631`).
function splitHostPort(local: string): { addr: string; port: string } {
  const colon = local.lastIndexOf(":");
  if (colon > 0 && /^\d+$/.test(local.slice(colon + 1))) {
    return { addr: local.slice(0, colon), port: local.slice(colon + 1) };
  }
  const dot = local.lastIndexOf(".");
  if (dot > 0 && /^\d+$/.test(local.slice(dot + 1))) {
    return { addr: local.slice(0, dot), port: local.slice(dot + 1) };
  }
  return colon > 0 ? { addr: local.slice(0, colon), port: local.slice(colon + 1) } : { addr: local, port: "" };
}

function parsePortsNetstat(body: string): PortRow[] {
  // `netstat -tulnp` columns: Proto Recv-Q Send-Q LocalAddress ForeignAddress State PID/Program
  const rows: PortRow[] = [];
  for (const line of body.split(/\r?\n/)) {
    const t = line.trim();
    if (!t || /^(Active|Proto)/i.test(t)) continue;
    const parts = t.split(/\s+/);
    // A BSD or macOS netstat gives a UDP socket no state column, and no
    // process column at all (that would take lsof).
    if (parts.length < 5) continue;
    const proto = parts[0];
    if (!/^(tcp|udp)/i.test(proto)) continue;
    const local = parts[3] || "";
    const state = /^udp/i.test(proto) ? "UNCONN" : (parts[5] || "");
    const procIdx = /^udp/i.test(proto) ? 5 : 6;
    const procField = parts[procIdx] || "";
    let proc = "", pid = "";
    if (procField && procField !== "-") {
      const m = procField.match(/^(\d+)\/(.+)$/);
      if (m) { pid = m[1]; proc = m[2]; }
    }
    const { addr, port } = splitHostPort(local);
    rows.push({
      proto: proto.toLowerCase().replace(/^tcp.*/, "tcp").replace(/^udp.*/, "udp"),
      state,
      localAddr: addr,
      localPort: port,
      process: proc,
      pid,
      hidden: !proc,
    });
  }
  return rows;
}

interface PortsData {
  engine: "ss" | "netstat" | "none" | "unknown";
  rows: PortRow[];
  partiallyHidden: boolean;
  available: boolean;
}
function parsePorts(raw: string): PortsData {
  const { engine, body } = detectPortsEngine(raw);
  // `none` = neither ss nor netstat installed (RHEL/ubi-minimal). `unknown` =
  // no ENGINE tag at all. Both surface the unavailable banner.
  if (engine === "unknown" || engine === "none") {
    return { engine, rows: [], partiallyHidden: false, available: false };
  }
  const rows = engine === "ss" ? parsePortsSs(body) : parsePortsNetstat(body);
  const partiallyHidden = rows.some(r => r.hidden);
  return { engine, rows, partiallyHidden, available: true };
}

// ---------- PROCESSES ----------

interface ProcRow {
  pid: string;
  user: string;
  cpu: number;    // %CPU (procps: cumulative over lifetime)
  mem: number;    // %MEM
  rssKb: number;  // resident set size, KiB
  command: string;
}
// `PSFMT:full` → `ps -eo pid,user,pcpu,pmem,rss,comm`; `PSFMT:aux` → BSD-style
// `ps aux`; `PSFMT:busybox` → BusyBox's `ps w` (PID USER VSZ STAT COMMAND, or
// PID USER TIME COMMAND where BusyBox is built with more of ps, as on Alpine),
// then a `PSSTAT` line and "pid %cpu %mem rssKiB" per process from /proc (the
// backend's INFO_SCRIPT_PROCESSES). All skip the header row and validate the
// PID.
function parseProcesses(raw: string): { available: boolean; rows: ProcRow[] } {
  const trimmed = raw.trim();
  if (!trimmed) return { available: false, rows: [] };
  const nl = trimmed.indexOf("\n");
  const header = nl >= 0 ? trimmed.slice(0, nl).trim() : trimmed;
  const m = header.match(/^PSFMT:(full|aux|busybox|none)$/);
  const fmt = m ? m[1] : "unknown";
  if (fmt === "none" || fmt === "unknown") return { available: false, rows: [] };
  let body = nl >= 0 ? trimmed.slice(nl + 1) : "";
  // BusyBox: the figures from /proc, by PID, after the PSSTAT line.
  const stats = new Map<string, { cpu: number; mem: number; rssKb: number }>();
  // Where BusyBox's COMMAND column starts: PID USER VSZ STAT COMMAND on
  // OpenWrt, PID USER TIME COMMAND on Alpine. Its header says which.
  let commandAt = 4;
  if (fmt === "busybox") {
    const at = body.search(/^PSSTAT\s*$/m);
    if (at >= 0) {
      for (const line of body.slice(at).split(/\r?\n/).slice(1)) {
        const p = line.trim().split(/\s+/);
        if (p.length === 4 && /^\d+$/.test(p[0])) {
          stats.set(p[0], { cpu: parseFloat(p[1]) || 0, mem: parseFloat(p[2]) || 0, rssKb: parseInt(p[3], 10) || 0 });
        }
      }
      body = body.slice(0, at);
    }
    const head = body.split(/\r?\n/).map((l) => l.trim().split(/\s+/)).find((p) => p[0] === "PID");
    const col = head ? head.indexOf("COMMAND") : -1;
    if (col >= 2) commandAt = col;
  }
  const rows: ProcRow[] = [];
  for (const line of body.split(/\r?\n/)) {
    const t = line.trim();
    if (!t || /^(PID|USER)\b/i.test(t)) continue;
    const parts = t.split(/\s+/);
    if (fmt === "full") {
      // pid user %cpu %mem rss comm...
      if (parts.length < 6) continue;
      if (!/^\d+$/.test(parts[0])) continue;
      rows.push({
        pid: parts[0],
        user: parts[1],
        cpu: parseFloat(parts[2]) || 0,
        mem: parseFloat(parts[3]) || 0,
        rssKb: parseInt(parts[4], 10) || 0,
        command: parts.slice(5).join(" "),
      });
    } else if (fmt === "busybox") {
      // pid user (vsz stat | time) command...
      if (parts.length <= commandAt) continue;
      if (!/^\d+$/.test(parts[0])) continue;
      const s = stats.get(parts[0]);
      rows.push({
        pid: parts[0],
        user: parts[1],
        cpu: s?.cpu ?? 0,
        mem: s?.mem ?? 0,
        rssKb: s?.rssKb ?? 0,
        command: parts.slice(commandAt).join(" "),
      });
    } else {
      // aux: user pid %cpu %mem vsz rss tty stat start time command...
      if (parts.length < 11) continue;
      if (!/^\d+$/.test(parts[1])) continue;
      rows.push({
        pid: parts[1],
        user: parts[0],
        cpu: parseFloat(parts[2]) || 0,
        mem: parseFloat(parts[3]) || 0,
        rssKb: parseInt(parts[5], 10) || 0,
        command: parts.slice(10).join(" "),
      });
    }
  }
  return { available: true, rows };
}

// KiB → compact human size for the RSS column.
function fmtKb(kb: number): string {
  if (!kb) return "—";
  if (kb < 1024) return `${kb}K`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb < 10 ? mb.toFixed(1) : Math.round(mb)}M`;
  return `${(mb / 1024).toFixed(1)}G`;
}

// ---------- SERVICES ----------

interface ServiceRow {
  unit: string;
  load: string;        // loaded | not-found | masked (systemd only)
  active: string;      // active | inactive | failed | activating; unknown (procd, not root)
  sub: string;         // running | dead | exited | failed; enabled | disabled (OpenRC, procd)
  desc: string;
}
// The service manager the probe found: the Services tab's actions go through it.
type ServiceManager = "systemd" | "openrc" | "procd";
interface ServicesData { available: boolean; manager: ServiceManager; rows: ServiceRow[] }
// `ENGINE:systemd` → systemctl list-units lines (unit load active sub desc…).
// `ENGINE:openrc` (Alpine) and `ENGINE:procd` (OpenWrt) → "name state boot":
// the state already in systemd's words, `boot` enabled or disabled.
function parseServices(raw: string): ServicesData {
  const m = raw.match(/^ENGINE:(systemd|openrc|procd|none)\s*\n?([\s\S]*)/);
  if (!m || m[1] === "none") return { available: false, manager: "systemd", rows: [] };
  const manager = m[1] as ServiceManager;
  const body = m[2];
  const rows: ServiceRow[] = [];
  for (const line of body.split(/\r?\n/)) {
    const t = line.trim();
    if (!t) continue;
    if (manager !== "systemd") {
      const p = t.split(/\s+/);
      if (p.length !== 3 || !/^[A-Za-z0-9._@-]+$/.test(p[0])) continue;
      rows.push({ unit: p[0], load: "", active: p[1], sub: p[2], desc: "" });
      continue;
    }
    // `●` markers from systemctl status (we use --plain to drop them, but be safe).
    const cleaned = t.replace(/^[●○]\s*/, "");
    const parts = cleaned.split(/\s+/);
    if (parts.length < 4) continue;
    rows.push({
      unit: parts[0],
      load: parts[1],
      active: parts[2],
      sub: parts[3],
      desc: parts.slice(4).join(" "),
    });
  }
  return { available: true, manager, rows };
}

// ---------- DOCKER ----------
// Docker tab now lives in DockerTab.tsx — it does its own lazy per-sub-tab
// fetching via dedicated docker commands instead of the bulky info-section
// probe, so first paint shows containers in ~200 ms rather than waiting for
// `docker stats` / `docker system df` to round-trip.

// Common error mapper — turn raw error strings into something a human can act on.
function describeError(err: string): { title: string; hint?: string } {
  const e = err.toLowerCase();
  if (e.includes("session is not connected") || e.includes("session not connected")) {
    return { title: t("Session is disconnected"), hint: t("Reconnect to fetch fresh data.") };
  }
  if (e.includes("timed out") || e.includes("timeout")) {
    return { title: t("Server didn't respond in time"), hint: t("It may be under load. Try again, or run the command in the terminal.") };
  }
  if (e.includes("permission denied") || e.includes("not authorized") || e.includes("interactive authentication")) {
    return { title: t("Permission denied"), hint: t("This action needs root. Configure NOPASSWD sudo or run as root.") };
  }
  return { title: err || t("Probe failed") };
}

// ---------- TAB STATE ----------

interface TabState<T> {
  loaded: boolean;
  loading: boolean;
  error: string | null;
  data: T | null;
  meta: { exec_ms: number; truncated: boolean } | null;
}
function freshTab<T>(): TabState<T> {
  return { loaded: false, loading: false, error: null, data: null, meta: null };
}

// Compact + minimal: no uppercase / letter-spacing (both widen text ~30% and
// were pushing the strip onto a second row on narrow panes), smaller height
// and padding. Keeps the strip to a single line on far more widths.
const subTabBase = "shrink-0 h-8 sm:h-7 px-2.5 rounded-lg flex items-center gap-1.5 text-[11px] font-semibold tracking-tight transition-all";
const subTabIdle = "text-zinc-400 bg-white/[0.04] border border-white/10 hover:bg-white/[0.08] hover:text-white";
const subTabActive = "bg-primary/10 text-primary border border-primary/20 shadow-inner";

const InfoPanel = ({ sessionId, disabled, visible = true, onOpenContainerTerminal }: InfoPanelProps) => {
  const t = useT();
  const [tab, setTab] = useState<SubTab>("overview");

  const [overview, setOverview] = useState<TabState<OverviewData>>(freshTab);
  const [network, setNetwork] = useState<TabState<NetworkData>>(freshTab);
  const [ports, setPorts] = useState<TabState<PortsData>>(freshTab);
  const [services, setServices] = useState<TabState<ServicesData>>(freshTab);
  // Docker tab has its own internal state (lives in DockerTab.tsx) so we
  // don't allocate a TabState here. The umbrella InfoPanel just renders
  // the component; its lazy fetch ladder runs independently.

  // Excludes docker — DockerTab owns its own per-sub-tab state and bypasses
  // this generic ssh_info_probe_section pipeline. Looking the docker tab up
  // here would be a type error AND a behavioural bug (running the heavy
  // umbrella probe needlessly).
  // Docker AND processes own their internal state + fetch cadence (processes
  // self-refreshes on a timer), so both bypass this generic probe pipeline.
  type ProbeSubTab = Exclude<SubTab, "docker" | "processes">;
  const stateMap: Record<ProbeSubTab, readonly [TabState<any>, React.Dispatch<React.SetStateAction<TabState<any>>>]> = {
    overview: [overview, setOverview] as const,
    network:  [network, setNetwork] as const,
    ports:    [ports, setPorts] as const,
    services: [services, setServices] as const,
  };
  // Synthetic "loaded" state for the docker tab so the header meta line and
  // refresh button can render uniformly; the real status lives inside
  // DockerTab itself.
  const dockerSentinel: TabState<null> = { loaded: true, loading: false, error: null, data: null, meta: null };
  const activeState: TabState<any> = (tab === "docker" || tab === "processes") ? dockerSentinel : stateMap[tab as ProbeSubTab][0];

  // Per-section token counter. We can't cancel an SSH exec channel from
  // the frontend (that would need a backend-side abort handle, out of
  // scope here), but we CAN discard the result when a stale probe returns.
  // Bumping the token on tab-switch means an in-flight probe for the old
  // tab won't stomp on the current tab's state, and won't leave the old
  // tab stuck in loading=true if the user switches back before it
  // resolves. Net effect: no visible bandwidth waste from stale updates.
  const tokenRef = useRef<Record<ProbeSubTab, number>>({
    overview: 0, network: 0, ports: 0, services: 0,
  });

  const fetchSection = async (which: SubTab) => {
    if (disabled) return;
    if (which === "docker") return; // handled inside DockerTab
    const setter = stateMap[which as ProbeSubTab][1] as (s: any) => void;
    const myToken = ++tokenRef.current[which as ProbeSubTab];
    setter((prev: TabState<any>) => ({ ...prev, loading: true, error: null }));
    try {
      const r = await invoke<SectionResult>("ssh_info_probe_section", { sessionId, section: which });
      if (tokenRef.current[which as ProbeSubTab] !== myToken) return;
      let parsed: any;
      switch (which) {
        case "overview": parsed = parseOverview(r.data); break;
        case "network":  parsed = parseNetwork(r.data); break;
        case "ports":    parsed = parsePorts(r.data); break;
        case "services": parsed = parseServices(r.data); break;
      }
      setter({
        loaded: true, loading: false, error: null,
        data: parsed,
        meta: { exec_ms: r.exec_ms, truncated: r.truncated },
      });
    } catch (e: any) {
      if (tokenRef.current[which as ProbeSubTab] !== myToken) return;
      const msg = typeof e === "string" ? e : (e?.message || t("Probe failed"));
      setter((prev: TabState<any>) => ({ ...prev, loading: false, error: msg }));
    }
  };

  // Lazy first fetch: when the user activates a tab that's never been
  // loaded, fire its probe exactly once. Per the user's spec, "every tab
  // should fetch when clicked, not all at once." The docker tab is the
  // exception — DockerTab does its own internal lazy fetching across its
  // sub-sub-tabs, so we skip the umbrella probe for it.
  useEffect(() => {
    if (disabled) return;
    // Only fetch while the panel is actually on screen — otherwise switching
    // sub-tabs behind a hidden panel (or the initial mount) would pull data
    // over SSH the user can't see. Becoming visible re-runs this and loads
    // whatever the active tab needs.
    if (!visible) return;
    if (tab === "docker" || tab === "processes") return;
    const [st] = stateMap[tab as ProbeSubTab];
    if (!st.loaded && !st.loading) {
      fetchSection(tab);
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab, disabled, sessionId, visible]);

  // On tab switch, invalidate in-flight probes for the tab we're leaving
  // by bumping every section's token in the cleanup. Placed in cleanup
  // (not the effect body) so we invalidate BEFORE the next lazy-fetch
  // effect runs and stakes a fresh token — otherwise we'd cancel the
  // just-started probe on the tab the user just landed on.
  useEffect(() => {
    return () => {
      for (const k of Object.keys(tokenRef.current) as ProbeSubTab[]) {
        tokenRef.current[k]++;
        // The reply of that probe is dropped now, so nothing else would end
        // its "loading": the tab would spin for good with Refresh off.
        stateMap[k][1]((prev) => (prev.loading ? { ...prev, loading: false } : prev));
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tab]);

  // ---------- Tab strip ----------
  // On narrow widths (split panes, phone) the tabs don't fit on one row.
  // ScrollableTabs then shows them as a dropdown, so the strip keeps one
  // row's height and every section stays one pick away — unlike the old
  // chevron-scroll pattern, which hid tabs behind interaction the user
  // couldn't discover.
  const SubTabStrip = (
    <div className="shrink-0 border-b border-white/5 bg-white/[0.02] px-3 py-2">
      <ScrollableTabs
        select={{
          value: tab,
          options: TABS.map(tb => ({ value: tb.id, label: t(tb.label) })),
          onChange: setTab,
          label: t("Section"),
        }}
      >
        {TABS.map(tb => {
          const Icon = tb.icon;
          return (
            <button
              key={tb.id}
              onClick={() => setTab(tb.id)}
              className={`${subTabBase} ${tab === tb.id ? subTabActive : subTabIdle}`}
            >
              <Icon size={12} /> {t(tb.label)}
            </button>
          );
        })}
      </ScrollableTabs>
    </div>
  );

  const fmtMeta = activeState.meta
    ? (activeState.meta.truncated
        ? t("Probed in {ms} ms · output truncated", { ms: activeState.meta.exec_ms })
        : t("Probed in {ms} ms", { ms: activeState.meta.exec_ms }))
    : activeState.loading ? t("Probing…") : activeState.loaded ? "" : t("Pending");

  return (
    <div className="flex-1 flex flex-col overflow-hidden">
      <div className="shrink-0 h-9 px-3 flex items-center justify-between border-b border-white/5 bg-white/[0.02] gap-2">
        <span className="text-[10px] text-zinc-500 truncate select-text">{fmtMeta}</span>
        {tab !== "docker" && tab !== "processes" && (
          <button
            onClick={() => fetchSection(tab)}
            disabled={activeState.loading || disabled}
            title={t("Refresh this tab")}
            className="h-9 sm:h-7 px-3 sm:px-2.5 rounded-md flex items-center gap-1.5 text-[11.5px] font-semibold text-zinc-300 bg-white/[0.04] border border-white/10 hover:bg-white/[0.08] hover:text-white disabled:opacity-40 disabled:cursor-not-allowed transition-all"
          >
            {activeState.loading ? <Loader2 size={12} className="animate-spin" /> : <RefreshCw size={12} />}
            <span>{t("Refresh")}</span>
          </button>
        )}
      </div>

      {SubTabStrip}

      <div className="flex-1 overflow-y-auto custom-scrollbar p-3 space-y-3 select-text">
        {disabled && (
          <BannerIcon tone="amber" icon={<AlertTriangle size={14} />}>
            {t("Session is not connected. Reconnect to fetch server info.")}
          </BannerIcon>
        )}

        {activeState.error && (() => {
          const e = describeError(activeState.error!);
          return (
            <div className="flex items-start gap-2 px-3 py-2 rounded-lg bg-red-500/5 border border-red-500/20 text-red-300 text-[11px]">
              <AlertCircle size={14} className="mt-0.5 shrink-0" />
              <div className="min-w-0">
                <div className="font-semibold">{e.title}</div>
                {e.hint && <div className="text-red-200/80 mt-0.5">{e.hint}</div>}
                <div className="opacity-70 mt-0.5 font-mono break-all">{activeState.error}</div>
              </div>
            </div>
          );
        })()}

        {activeState.loading && !activeState.data && (
          <div className="flex items-center gap-2 text-zinc-400 text-[11px]">
            <Loader2 size={14} className="animate-spin" /> {t("Probing {section}…", { section: tab })}
          </div>
        )}

        {tab === "overview" && overview.data && <OverviewTab data={overview.data} />}
        {tab === "network"  && network.data  && <NetworkTab sessionId={sessionId} data={network.data} />}
        {tab === "ports"    && ports.data    && <PortsTab data={ports.data} sessionId={sessionId} onRefresh={() => fetchSection("ports")} />}
        {tab === "processes" && <ProcessesTab sessionId={sessionId} disabled={disabled} visible={visible} />}
        {tab === "services" && services.data && (
          <ServicesTab
            sessionId={sessionId}
            data={services.data}
            onRefresh={() => fetchSection("services")}
          />
        )}
        {tab === "docker" && (
          <DockerTab
            sessionId={sessionId}
            disabled={disabled}
            onOpenContainerTerminal={(name, useSudo) => onOpenContainerTerminal?.(name, useSudo)}
          />
        )}
      </div>
    </div>
  );
};

// ============== Sub-tabs ==============

// Overview pairs its cards 2-per-row ONLY when the panel itself is wide enough
// (≥480px), collapsing to 1-per-row (each card a full row) otherwise. The
// breakpoint is a CONTAINER query against this tab's own width — not the
// viewport — because InfoPanel lives in the resizable tool pane, which is often
// narrow even on a wide window. A viewport `@media` query here forced two
// cramped columns into a skinny pane and mangled the content. The bottom row
// pairs Memory with Disks; both use `items-stretch` so they share a track
// height, and the Disks card's body scrolls internally past a few entries so it
// doesn't shove Memory off-screen on short windows.
const OverviewTab = ({ data }: { data: OverviewData }) => {
  const t = useT();
  const cpuTxt = data.cpuCount ? tn(data.cpuCount, "{count} core", "{count} cores") : "—";
  return (
    <div className="min-h-full flex flex-col gap-4 [container-type:inline-size]">
      {/* Row 1: Identity | Runtime */}
      <div className="grid gap-4 grid-cols-1 [@container(min-width:480px)]:grid-cols-2 items-stretch">
        <InfoCard title={t("Identity")} icon={<Server size={12} />} className="h-full" bodyClassName="!p-4 space-y-1">
          <KV label={t("Hostname")} value={data.hostname || "—"} copyable />
          <KV label={t("OS")} value={data.os || "—"} copyable />
          <KV label={t("Kernel")} value={data.uname || "—"} copyable />
        </InfoCard>

        <InfoCard title={t("Runtime")} icon={<Clock size={12} />} className="h-full" bodyClassName="!p-4 space-y-1">
          <KV label={t("Uptime")} value={data.uptime} icon={<Clock size={11} />} />
          {data.load && (
            <KV label={t("Load avg (1m · 5m · 15m)")} value={`${data.load.l1.toFixed(2)} · ${data.load.l5.toFixed(2)} · ${data.load.l15.toFixed(2)}`} icon={<Activity size={11} />} />
          )}
          <KV label={t("CPU")} value={cpuTxt} icon={<Cpu size={11} />} />
        </InfoCard>
      </div>

      {/* Row 2: Memory | Disks (paired). Disks grows to take remaining
          vertical space via flex-1 on this wrapper, and its body scrolls
          internally so Memory isn't squashed when there are many disks. */}
      <div className="grid gap-4 grid-cols-1 [@container(min-width:480px)]:grid-cols-2 items-stretch flex-1 min-h-0">
        {data.mem ? (
          <InfoCard title={t("Memory")} icon={<MemoryStick size={12} />} className="h-full" bodyClassName="!p-4 space-y-3">
            <Meter label={t("RAM")} used={data.mem.usedMem} total={data.mem.totalMem} />
            {data.mem.totalSwap > 0 && (
              <Meter label={t("Swap")} used={data.mem.usedSwap} total={data.mem.totalSwap} />
            )}
          </InfoCard>
        ) : <div />}

        {data.disks.length > 0 ? (
          <InfoCard
            title={t("Disks · {count}", { count: data.disks.length })}
            icon={<HardDrive size={12} />}
            className="h-full flex flex-col min-h-0"
            bodyClassName="!p-4 flex-1 min-h-0 overflow-y-auto custom-scrollbar space-y-3"
          >
            {data.disks.map((d, i) => (
              <div key={i}>
                <div className="flex items-baseline justify-between text-[11px] mb-1 gap-2">
                  <span className="text-zinc-200 font-mono truncate min-w-0 flex-1">{d.mount}</span>
                  {/* fsType may be empty on the no-type df fallback (busybox);
                      device can be very long (LVM paths) so it truncates too. */}
                  <span
                    className="text-zinc-500 shrink text-[10px] font-mono truncate max-w-[45%]"
                    title={`${d.fsType ? d.fsType + " · " : ""}${d.device}`}
                  >
                    {d.fsType ? `${d.fsType} · ` : ""}{d.device}
                  </span>
                </div>
                <Meter label="" used={d.used} total={d.size} compact />
              </div>
            ))}
          </InfoCard>
        ) : <div />}
      </div>
    </div>
  );
};

const NetworkTab = ({ sessionId, data }: { sessionId: string; data: NetworkData }) => {
  const t = useT();
  const [showAllNics, setShowAllNics] = useState(false);
  const [filter, setFilter] = useState("");
  const filtered = useMemo(() => {
    if (!filter.trim()) return data.nics;
    const f = filter.toLowerCase();
    return data.nics.filter(n =>
      n.name.toLowerCase().includes(f) ||
      n.mac.toLowerCase().includes(f) ||
      n.addrs.some(a => a.local.toLowerCase().includes(f))
    );
  }, [data.nics, filter]);
  const visible = showAllNics ? filtered : filtered.slice(0, NIC_INITIAL_CAP);
  const upCount = data.nics.filter(n => n.state === "UP").length;

  return (
    <div className="space-y-3">
      <InfoCard
        title={t("Interfaces · {up} up / {total} total", { up: upCount, total: data.nics.length })}
        icon={<Wifi size={12} />}
        toolbar={
          <FilterInput value={filter} onChange={setFilter} placeholder={t("Filter by name / IP / MAC")} />
        }
      >
        {filtered.length === 0 ? (
          <Empty>{t("No NICs match.")}</Empty>
        ) : (
          <div className="grid grid-cols-1 [@media(min-width:560px)]:grid-cols-2 gap-2">
            {visible.map(n => (
              <div key={n.name} className="bg-black/30 border border-white/5 rounded-lg p-2.5">
                <div className="flex items-center justify-between gap-2 mb-1.5">
                  <span className="text-[12px] font-mono font-bold text-white truncate">{n.name}</span>
                  <StatusBadge tone={n.state === "UP" ? "green" : "zinc"}>{n.state}</StatusBadge>
                </div>
                <div className="text-[10px] text-zinc-500 font-mono mb-1 flex items-center gap-1 min-w-0">
                  <span className="truncate min-w-0">{n.mac ? <CopyValue value={n.mac}>{n.mac}</CopyValue> : "—"}</span>
                  <span className="shrink-0">{t("· MTU {mtu}", { mtu: n.mtu || "—" })}</span>
                </div>
                {n.addrs.length === 0 ? (
                  <div className="text-[10px] text-zinc-600 italic">{t("no addresses")}</div>
                ) : (
                  <div className="space-y-0.5">
                    {n.addrs.map((a, i) => (
                      // items-start + break-all: full IPv6 addresses WRAP and stay
                      // readable instead of truncating away half the address.
                      <div key={i} className="text-[11px] font-mono text-zinc-300 flex items-start gap-2">
                        <span className="text-[9px] uppercase text-zinc-500 w-6 shrink-0 mt-0.5">
                          {a.family === "inet" ? "v4" : a.family === "inet6" ? "v6" : a.family}
                        </span>
                        <span className="min-w-0 break-all">
                          <CopyValue value={a.local}>
                            <span>{a.local}<span className="text-zinc-500">/{a.prefixlen}</span></span>
                          </CopyValue>
                        </span>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            ))}
          </div>
        )}
        {filtered.length > NIC_INITIAL_CAP && (
          <button
            onClick={() => setShowAllNics(s => !s)}
            className="mt-2 w-full h-8 rounded-lg border border-white/10 text-[11px] font-semibold text-zinc-400 hover:bg-white/5 hover:text-white transition-all"
          >
            {showAllNics ? t("Show fewer") : t("Show all {count}", { count: filtered.length })}
          </button>
        )}
      </InfoCard>

      {data.routes.length > 0 && (
        <InfoCard title={t("Routes ({count})", { count: data.routes.length })} icon={<NetIcon size={12} />}>
          <div className="space-y-1">
            {data.routes.slice(0, 30).map((r, i) => (
              <div key={i} className="flex items-center gap-2 text-[11px] font-mono px-2 py-1 rounded bg-black/30 border border-white/5">
                <span className="text-zinc-200 truncate min-w-0 flex-1">{r.dst}</span>
                {r.via && <span className="text-zinc-500 shrink-0">{t("via {gateway}", { gateway: r.via })}</span>}
                {r.dev && <span className="text-primary/80 shrink-0">{r.dev}</span>}
              </div>
            ))}
            {data.routes.length > 30 && (
              <div className="text-[10px] text-zinc-500 italic px-2 pt-1">{t("+{count} more", { count: data.routes.length - 30 })}</div>
            )}
          </div>
        </InfoCard>
      )}

      {data.dns.servers.length > 0 && (
        <InfoCard title={t("DNS Servers ({count})", { count: data.dns.servers.length })} icon={<Globe size={12} />}>
          <div className="space-y-1">
            {data.dns.servers.map((s, i) => (
              <div key={i} className="flex items-center gap-2 text-[11px] font-mono px-2 py-1 rounded bg-black/30 border border-white/5">
                <Globe size={11} className="text-primary/70 shrink-0" />
                <span className="text-zinc-200 truncate min-w-0 flex-1">
                  <CopyValue value={s}>{s}</CopyValue>
                </span>
                {data.dns.stub && isResolvedStub(s) && (
                  <span className="text-[9px] uppercase tracking-wider text-amber-400/80 shrink-0">{t("stub")}</span>
                )}
              </div>
            ))}
          </div>
          {data.dns.stub && data.dns.servers.some(s => !isResolvedStub(s)) && (
            <div className="text-[10px] text-zinc-500 italic mt-2 px-1">
              {t("Resolved through the local systemd-resolved stub (127.0.0.53).")}
            </div>
          )}
        </InfoCard>
      )}

      <FirewallCard sessionId={sessionId} fw={data.firewall} />
    </div>
  );
};

// ---------- FIREWALL ----------
// Two-stage render: the network probe returns per-chain summaries (chain
// name + rule count + policy/type). Rendering starts collapsed so we send
// ~1-2 KB on first paint instead of the 50-500 KB the raw ruleset would
// cost. Expanding a chain triggers a single-chain fetch via the dedicated
// ssh_iptables_chain / ssh_nft_chain commands; the response is cached in
// component state so re-collapsing / re-expanding is free.

interface FirewallCardProps { sessionId: string; fw: FirewallData; }
// One chain's rules (ssh_iptables_chain / ssh_nft_chain). `cut`: they went
// past the 64 KB read, and end early.
interface FwChainText { text: string; cut: boolean; }
const FirewallCard = ({ sessionId, fw }: FirewallCardProps) => {
  const t = useT();
  const [openChains, setOpenChains] = useState<Record<string, boolean>>({});
  const [chainRules, setChainRules] = useState<Record<string, { loading: boolean; error: string | null; text: string | null; cut?: boolean }>>({});
  const [filter, setFilter] = useState("");

  // Composite key: chain names aren't globally unique across tables/families
  // (e.g. FORWARD exists in both `filter` and `mangle`), so key by
  // engine + fully-qualified location + name so expanded state doesn't
  // spill between chains that share a display name.
  const keyOf = (c: FwChainSummary) =>
    fw.engine === "iptables" ? `ipt:${c.table}:${c.name}` : `nft:${c.family}:${c.table}:${c.name}`;

  // Only DROP/REJECT chains auto-expand — those are actively blocking
  // traffic so the operator likely wants to see rules immediately.
  // Everything else stays collapsed to preserve the bandwidth win: no chain
  // fetch until the user clicks.
  const chainOpen = (c: FwChainSummary) =>
    openChains[keyOf(c)] ?? ((c.policy === "DROP" || c.policy === "REJECT") && c.count > 0);

  // The data the rules are for. A Refresh brings new data: the rules loaded
  // for the old are dropped, and so is an answer still on its way.
  const dataRef = useRef(fw);
  useEffect(() => {
    dataRef.current = fw;
    setChainRules({});
  }, [fw]);

  const fetchChain = async (c: FwChainSummary) => {
    const k = keyOf(c);
    const existing = chainRules[k];
    if (existing && (existing.loading || existing.text !== null)) return;
    setChainRules(prev => ({ ...prev, [k]: { loading: true, error: null, text: null } }));
    try {
      const r = fw.engine === "iptables"
        ? await invoke<FwChainText>("ssh_iptables_chain", { sessionId, table: c.table, chain: c.name })
        : await invoke<FwChainText>("ssh_nft_chain", { sessionId, family: c.family, table: c.table, chain: c.name });
      if (dataRef.current !== fw) return;
      setChainRules(prev => ({ ...prev, [k]: { loading: false, error: null, text: r.text, cut: r.cut } }));
    } catch (e: any) {
      if (dataRef.current !== fw) return;
      const msg = typeof e === "string" ? e : (e?.message || t("chain fetch failed"));
      setChainRules(prev => ({ ...prev, [k]: { loading: false, error: msg, text: null } }));
    }
  };

  // An open chain without its rules loads them as a click does: one open on
  // its own, and one still open after a Refresh.
  useEffect(() => {
    if (fw.denied) return;
    for (const c of fw.chains) {
      if (c.count > 0 && chainOpen(c) && !chainRules[keyOf(c)]) fetchChain(c);
    }
  });

  if (fw.engine === "none") {
    return (
      <InfoCard title={t("Firewall")} icon={<Shield size={12} />}>
        <BannerIcon tone="zinc" icon={<AlertCircle size={14} />}>
          {tx("No firewall tool ({firewalld}, {ufw}, {iptables}, or {nft}) is active on this host.", {
            firewalld: <code className="font-mono px-1">firewalld</code>,
            ufw: <code className="font-mono px-1">ufw</code>,
            iptables: <code className="font-mono px-1">iptables</code>,
            nft: <code className="font-mono px-1">nft</code>,
          })}
        </BannerIcon>
      </InfoCard>
    );
  }

  // firewalld (RHEL/Fedora): show active zones with their allowed services and
  // ports — the operator-facing abstraction, not the raw chains it generates.
  if (fw.engine === "firewalld") {
    const zones = fw.zones ?? [];
    return (
      <InfoCard
        title={tn(zones.length, "Firewall · firewalld · {count} zone", "Firewall · firewalld · {count} zones")}
        icon={<Shield size={12} />}
        actions={fw.usedSudo ? <StatusBadge tone="zinc">sudo</StatusBadge> : undefined}
      >
        {zones.length === 0 ? (
          <Empty>{t("No active zones reported.")}</Empty>
        ) : (
          <div className="space-y-1.5">
            {zones.map((z) => (
              <div key={z.name} className="bg-black/30 border border-white/5 rounded-lg px-2.5 py-2">
                <div className="flex items-center gap-2 mb-1.5">
                  <span className="text-[11px] font-mono font-bold text-white truncate">{z.name}</span>
                  {z.isDefault && <StatusBadge tone="green">{t("default")}</StatusBadge>}
                  {z.interfaces.length > 0 && (
                    <span className="text-[9.5px] text-zinc-500 font-mono truncate">{z.interfaces.join(", ")}</span>
                  )}
                </div>
                <div className="space-y-1">
                  {([[tk("services"), z.services, tk("none|services")], [tk("ports"), z.ports, tk("none|ports")]] as const).map(([label, items, none]) => (
                    <div key={label} className="flex items-start gap-2">
                      <span className="text-[11px] text-zinc-500 capitalize w-12 shrink-0 pt-1">{t(label)}</span>
                      {items.length ? (
                        <div className="flex flex-wrap gap-1">
                          {items.map((it) => (
                            <span key={it} className="text-[10px] font-mono text-zinc-300 bg-white/[0.04] border border-white/5 rounded px-1.5 py-0.5">{it}</span>
                          ))}
                        </div>
                      ) : (
                        <span className="text-[10px] text-zinc-600 italic pt-0.5">{t(none)}</span>
                      )}
                    </div>
                  ))}
                </div>
              </div>
            ))}
          </div>
        )}
      </InfoCard>
    );
  }

  // ufw (Debian/Ubuntu): the `ufw status verbose` output is already a clean,
  // human-readable rule table — show it verbatim in a monospace block.
  if (fw.engine === "ufw") {
    return (
      <InfoCard
        title={t("Firewall · ufw")}
        icon={<Shield size={12} />}
        actions={
          <>
            <StatusBadge tone="green">{t("active|firewall")}</StatusBadge>
            {fw.usedSudo && <StatusBadge tone="zinc">sudo</StatusBadge>}
          </>
        }
      >
        {fw.ufwText ? (
          <div className="max-h-[40vh] overflow-auto custom-scrollbar bg-black/30 border border-white/5 rounded-lg">
            <pre className="text-[10.5px] font-mono text-zinc-300 px-2.5 py-1.5 select-text whitespace-pre">{fw.ufwText}</pre>
          </div>
        ) : (
          <Empty>{t("No rules reported.")}</Empty>
        )}
      </InfoCard>
    );
  }
  if (fw.denied) {
    return (
      <InfoCard
        title={t("Firewall · {engine}", { engine: fw.engine })}
        icon={<Shield size={12} />}
        actions={<StatusBadge tone="amber">{t("denied")}</StatusBadge>}
      >
        <BannerIcon tone="amber" icon={<ShieldAlert size={14} />}>
          {tx("Couldn't read {engine} rules — needs root and passwordless sudo isn't configured. Reconnect as root or grant {nopasswd} sudo for this command.", {
            engine: <code className="font-mono px-1">{fw.engine}</code>,
            nopasswd: <code className="font-mono px-1">NOPASSWD</code>,
          })}
        </BannerIcon>
      </InfoCard>
    );
  }

  const chains = fw.chains;
  const totalRules = chains.reduce((n, c) => n + c.count, 0);
  const needle = filter.trim().toLowerCase();
  const label = fw.engine === "iptables" ? "iptables" : "nftables";

  // Filtering — chain-name / table / family only. We don't have rule text on
  // first paint, so a text-body filter would need to bulk-fetch every chain
  // (defeating the whole optimization). Keep it lightweight: match against
  // the metadata we already have.
  const visibleChains = needle
    ? chains.filter(c =>
        c.name.toLowerCase().includes(needle) ||
        c.table.toLowerCase().includes(needle) ||
        (c.family && c.family.toLowerCase().includes(needle)) ||
        (c.policy && c.policy.toLowerCase().includes(needle))
      )
    : chains;

  return (
    <InfoCard
      title={t("Firewall · {engine} · {chains} chains · {rules} rules", { engine: label, chains: chains.length, rules: totalRules })}
      icon={<Shield size={12} />}
      actions={fw.usedSudo ? <StatusBadge tone="zinc">sudo</StatusBadge> : undefined}
      toolbar={<FilterInput value={filter} onChange={setFilter} placeholder={t("Filter chains")} />}
    >
      {visibleChains.length === 0 ? (
        <Empty>{chains.length === 0 ? t("No chains reported.") : t("No chains match.")}</Empty>
      ) : (
        <div className="space-y-1.5">
          {visibleChains.map((c) => {
            const k = keyOf(c);
            const open = chainOpen(c);
            const polTone = c.policy === "DROP" || c.policy === "REJECT" ? "red"
              : c.policy === "ACCEPT" ? "green" : "zinc";
            const detail = chainRules[k];
            // Location suffix: for iptables it's `[table]`, for nft it's `[family/table]`.
            const loc = fw.engine === "iptables" ? c.table : `${c.family}/${c.table}`;
            return (
              <div key={k} className="bg-black/30 border border-white/5 rounded-lg overflow-hidden">
                <button
                  onClick={() => {
                    const next = !open;
                    setOpenChains(prev => ({ ...prev, [k]: next }));
                    if (next && c.count > 0) fetchChain(c);
                  }}
                  className="w-full px-2.5 py-1.5 flex items-center gap-2 text-left hover:bg-white/[0.03] transition-all"
                >
                  <ChevronRightIcon open={open} />
                  <span className="text-[11px] font-mono font-bold text-white truncate">{c.name}</span>
                  <span className="text-[9.5px] text-zinc-500 shrink-0 font-mono">{loc}</span>
                  {c.policy && c.policy !== "-" && <StatusBadge tone={polTone as any}>{c.policy}</StatusBadge>}
                  <span className="text-[9.5px] text-zinc-500 ml-auto shrink-0">
                    {tn(c.count, "{count} rule", "{count} rules")}
                  </span>
                </button>
                {open && (
                  c.count === 0 ? (
                    <div className="px-3 py-2 text-[10px] text-zinc-600 italic border-t border-white/5">{t("empty")}</div>
                  ) : detail?.loading ? (
                    <div className="px-3 py-2 text-[10px] text-zinc-500 border-t border-white/5 flex items-center gap-2">
                      <Loader2 size={11} className="animate-spin" /> {t("Loading…")}
                    </div>
                  ) : detail?.error ? (
                    <div className="px-3 py-2 text-[10px] text-red-300 border-t border-white/5 font-mono">{detail.error}</div>
                  ) : detail?.text != null ? (
                    <div className="border-t border-white/5 max-h-[40vh] overflow-auto custom-scrollbar">
                      <pre className="text-[10.5px] font-mono text-zinc-300 px-2.5 py-1.5 select-text whitespace-pre">
                        {detail.text.trim() || <span className="text-zinc-600 italic">{t("empty")}</span>}
                      </pre>
                      {detail.cut && <div className="px-2.5 pb-1.5 text-[10px] text-amber-300">{t("Only the first 64 KB of this chain is shown.")}</div>}
                    </div>
                  ) : null
                )}
              </div>
            );
          })}
        </div>
      )}
    </InfoCard>
  );
};

// Inline chevron used by the firewall chain disclosure. Kept local because
// the rotation is the only behavior — pulling in a button-with-chevron from
// somewhere else would be heavier than this 6-line component.
const ChevronRightIcon = ({ open }: { open: boolean }) => (
  <svg width="10" height="10" viewBox="0 0 24 24" fill="none" stroke="currentColor"
       strokeWidth="2.5" className={`text-zinc-500 transition-transform shrink-0 ${open ? "rotate-90" : ""}`}>
    <polyline points="9 18 15 12 9 6" />
  </svg>
);

const PortsTab = ({ data, sessionId, onRefresh }: { data: PortsData; sessionId: string; onRefresh: () => void }) => {
  const t = useT();
  const [filter, setFilter] = useState("");
  const [protoFilter, setProtoFilter] = useState<"all" | "tcp" | "udp">("all");
  const [killing, setKilling] = useState<Record<string, boolean>>({});
  const [killError, setKillError] = useState<string | null>(null);
  const confirm = useConfirm();

  const killProc = async (pid: string, name: string) => {
    const ok = await confirm({
      title: t("Kill PID {pid}?", { pid }),
      message: name
        ? t("Send SIGTERM to {name} — it will stop listening on its port.", { name })
        : t("Send SIGTERM to this process — it will stop listening on its port."),
      destructive: true,
      okLabel: t("Kill"),
    });
    if (!ok) return;
    setKilling(k => ({ ...k, [pid]: true }));
    setKillError(null);
    try {
      const r = await invoke<SystemctlResult>("ssh_kill_process", { sessionId, pid: parseInt(pid, 10), signal: "TERM" });
      if (!r.success) setKillError(t("PID {pid}: {error}", { pid, error: r.stdout || t("kill exited {code}", { code: r.exit_code }) }));
      else setTimeout(onRefresh, 500);
    } catch (e: any) {
      setKillError(t("PID {pid}: {error}", { pid, error: typeof e === "string" ? e : (e?.message || t("kill failed")) }));
    } finally {
      setKilling(k => ({ ...k, [pid]: false }));
    }
  };

  const filtered = useMemo(() => {
    let rows = data.rows;
    if (protoFilter !== "all") rows = rows.filter(r => r.proto === protoFilter);
    if (filter.trim()) {
      const f = filter.toLowerCase();
      rows = rows.filter(r =>
        r.localPort.includes(f) ||
        r.localAddr.toLowerCase().includes(f) ||
        r.process.toLowerCase().includes(f) ||
        r.pid.includes(f)
      );
    }
    return rows;
  }, [data.rows, filter, protoFilter]);

  // Group by proto for stable, easy-to-scan output.
  const tcp = filtered.filter(r => r.proto === "tcp");
  const udp = filtered.filter(r => r.proto === "udp");

  if (!data.available) {
    return (
      <BannerIcon tone="amber" icon={<AlertTriangle size={14} />}>
        {tx("Neither {ss} nor {netstat} is available. Install {iproute2} on the host to enable this tab.", {
          ss: <code className="font-mono px-1">ss</code>,
          netstat: <code className="font-mono px-1">netstat</code>,
          iproute2: <code className="font-mono px-1">iproute2</code>,
        })}
      </BannerIcon>
    );
  }

  return (
    <div className="space-y-3">
      {data.partiallyHidden && (
        <BannerIcon tone="amber" icon={<ShieldAlert size={14} />}>
          {t("Some process names are hidden because your user doesn't own them. Reconnect as root or grant NOPASSWD sudo to see all.")}
        </BannerIcon>
      )}
      {killError && (
        <BannerIcon tone="red" icon={<AlertTriangle size={14} />}>{killError}</BannerIcon>
      )}

      <InfoCard
        title={t("Listening · {tcp} tcp · {udp} udp", { tcp: tcp.length, udp: udp.length })}
        icon={<Plug size={12} />}
        toolbar={
          <div className="flex items-center gap-1.5 flex-wrap">
            <ProtoPill active={protoFilter === "all"} onClick={() => setProtoFilter("all")}>{t("All")}</ProtoPill>
            <ProtoPill active={protoFilter === "tcp"} onClick={() => setProtoFilter("tcp")}>TCP</ProtoPill>
            <ProtoPill active={protoFilter === "udp"} onClick={() => setProtoFilter("udp")}>UDP</ProtoPill>
            <div className="flex-1 min-w-[120px]">
              <FilterInput value={filter} onChange={setFilter} placeholder={t("Port / address / process")} />
            </div>
          </div>
        }
      >
        {filtered.length === 0 ? (
          <Empty>{data.rows.length === 0 ? t("No listening sockets reported.") : t("No matches.")}</Empty>
        ) : (
          // Tabular layout — everything aligned in columns so a socket's proto /
          // port / bind / state / process / pid read at a glance. `table-fixed`
          // is the key: it gives each column a definite width so the address &
          // process cells actually truncate (full value on hover) instead of
          // stretching the table and forcing endless horizontal scroll. Fixed
          // columns hold the short fields; the two flexible columns absorb the
          // slack. `min-w` keeps it readable, scrolling only when the pane is
          // genuinely too narrow.
          <div className="overflow-x-auto custom-scrollbar -mx-1 px-1">
            <table className="w-full min-w-[460px] table-fixed border-collapse text-[11px] font-mono">
              <thead>
                <tr className="text-left text-[11px] text-zinc-500 border-b border-white/10">
                  <th className="font-bold px-2 py-1.5 w-[46px]">{t("Proto")}</th>
                  <th className="font-bold px-2 py-1.5 w-[54px]">{t("Port")}</th>
                  <th className="font-bold px-2 py-1.5">{t("Address")}</th>
                  <th className="font-bold px-2 py-1.5 w-[72px]">{t("State")}</th>
                  <th className="font-bold px-2 py-1.5">{t("Process")}</th>
                  <th className="font-bold px-2 py-1.5 w-[52px]">{t("PID")}</th>
                  <th className="font-bold px-1 py-1.5 w-[36px]"></th>
                </tr>
              </thead>
              <tbody>
                {filtered.map((r, i) => {
                  const anyBind = r.localAddr === "0.0.0.0" || r.localAddr === "*" || r.localAddr === "::";
                  return (
                    <tr key={i} className="border-b border-white/5 hover:bg-white/5">
                      <td className="px-2 py-1 align-middle">
                        <span className={`text-[9px] px-1 py-0.5 rounded font-bold uppercase ${r.proto === "tcp" ? "bg-sky-500/15 text-sky-300 border border-sky-500/30" : "bg-amber-500/15 text-amber-300 border border-amber-500/30"}`}>{r.proto}</span>
                      </td>
                      <td className="px-2 py-1 align-middle font-bold text-white whitespace-nowrap">
                        {r.localPort ? <CopyValue value={r.localPort}>{r.localPort}</CopyValue> : "—"}
                      </td>
                      <td className="px-2 py-1 align-middle text-zinc-400 truncate" title={r.localAddr}>
                        {r.localAddr ? (anyBind ? <span className="text-zinc-600">{r.localAddr}</span> : <CopyValue value={r.localAddr}>{r.localAddr}</CopyValue>) : ""}
                      </td>
                      <td className="px-2 py-1 align-middle text-[10px] uppercase tracking-wider text-zinc-500 truncate" title={r.state}>{r.state || ""}</td>
                      <td className="px-2 py-1 align-middle text-zinc-200 truncate" title={r.process}>
                        {r.process ? <CopyValue value={r.process}>{r.process}</CopyValue> : <span className="text-zinc-600 italic">{t("hidden")}</span>}
                      </td>
                      <td className="px-2 py-1 align-middle text-zinc-500 whitespace-nowrap">{r.pid || ""}</td>
                      <td className="px-1 py-1 align-middle text-right">
                        {r.pid && (
                          <button
                            onClick={() => killProc(r.pid, r.process)}
                            disabled={!!killing[r.pid]}
                            title={t("Kill PID {pid} (SIGTERM)", { pid: r.pid })}
                            className="p-1 rounded text-zinc-500 hover:text-red-300 hover:bg-red-500/10 disabled:opacity-40 transition-colors"
                          >
                            {killing[r.pid] ? <Loader2 size={12} className="animate-spin" /> : <Square size={11} />}
                          </button>
                        )}
                      </td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </div>
        )}
      </InfoCard>
    </div>
  );
};

const REFRESH_OPTIONS: { label: string; ms: number }[] = [
  { label: tk("Manual"), ms: 0 },
  { label: tk("1s"), ms: 1000 },
  { label: tk("2s"), ms: 2000 },
  { label: tk("5s"), ms: 5000 },
];

// Self-contained live process monitor. Unlike the other Info tabs it owns its
// own fetch + auto-refresh cadence (default 2s, configurable / manual) instead
// of going through the umbrella probe pipeline, so a 1s refresh doesn't flicker
// the shared loading state. Simple summary table with the vital columns only,
// horizontal scroll for long command lines, sortable by CPU/MEM, kill per row.
const ProcessesTab = ({ sessionId, disabled, visible = true }: { sessionId: string; disabled?: boolean; visible?: boolean }) => {
  const t = useT();
  const [rows, setRows] = useState<ProcRow[]>([]);
  const [available, setAvailable] = useState(true);
  const [err, setErr] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [lastMs, setLastMs] = useState<number | null>(null);
  const [intervalMs, setIntervalMs] = useState(2000);
  const [filter, setFilter] = useState("");
  const [sortKey, setSortKey] = useState<"cpu" | "mem">("cpu");
  const [killing, setKilling] = useState<Record<string, boolean>>({});
  const confirm = useConfirm();

  // Also pause when the OS window is minimized/hidden, or the phone's app is in
  // the background (its WebView still says it is visible; usePageShown hears
  // it from the backend). `visible` only tracks the in-app Info tool being on
  // screen in a session in front; without this the 2s poll would keep hitting
  // the server over SSH while nobody's watching. Re-shows trigger a fresh fetch.
  const winShown = usePageShown();

  // The timer skips a tick while the last probe still runs (on a slow server
  // they would pile up), and only the newest answer counts.
  const inFlight = useRef(false);
  const fetchSeq = useRef(0);
  const fetchNow = useCallback(async () => {
    if (disabled || !visible) return;
    const seq = ++fetchSeq.current;
    inFlight.current = true;
    setLoading(true);
    try {
      const r = await invoke<SectionResult>("ssh_info_probe_section", { sessionId, section: "processes" });
      if (seq !== fetchSeq.current) return;
      const p = parseProcesses(r.data);
      setRows(p.rows);
      setAvailable(p.available);
      setLastMs(r.exec_ms);
      setErr(null);
    } catch (e: any) {
      if (seq !== fetchSeq.current) return;
      setErr(typeof e === "string" ? e : (e?.message || t("probe failed")));
    } finally {
      if (seq === fetchSeq.current) {
        inFlight.current = false;
        setLoading(false);
      }
    }
  }, [sessionId, disabled, visible]);

  // Fetch when the tab becomes visible again — the in-app tab shown AND the OS
  // window shown — and on session change. While either is hidden we fetch
  // nothing (no snapshot, no timer), so a backgrounded Info panel never pulls
  // process data over SSH.
  useEffect(() => { if (visible && winShown) fetchNow(); }, [fetchNow, visible, winShown]);
  // Auto-refresh timer — off when Manual (intervalMs 0), the session is down,
  // the panel is off screen, or the OS window is minimized/hidden.
  useEffect(() => {
    if (!intervalMs || disabled || !visible || !winShown) return;
    const id = setInterval(() => { if (!inFlight.current) void fetchNow(); }, intervalMs);
    return () => clearInterval(id);
  }, [intervalMs, disabled, visible, winShown, fetchNow]);

  const killProc = async (row: ProcRow) => {
    const ok = await confirm({
      title: t("Kill PID {pid}?", { pid: row.pid }),
      message: t("Send SIGTERM to \"{command}\" ({user}).", { command: row.command, user: row.user }),
      destructive: true,
      okLabel: t("Kill"),
    });
    if (!ok) return;
    setKilling(k => ({ ...k, [row.pid]: true }));
    try {
      const r = await invoke<SystemctlResult>("ssh_kill_process", { sessionId, pid: parseInt(row.pid, 10), signal: "TERM" });
      if (!r.success) setErr(t("PID {pid}: {error}", { pid: row.pid, error: r.stdout || t("kill exited {code}", { code: r.exit_code }) }));
      setTimeout(fetchNow, 400);
    } catch (e: any) {
      setErr(t("PID {pid}: {error}", { pid: row.pid, error: typeof e === "string" ? e : (e?.message || t("kill failed")) }));
    } finally {
      setKilling(k => ({ ...k, [row.pid]: false }));
    }
  };

  const filtered = useMemo(() => {
    let rs = rows;
    if (filter.trim()) {
      const f = filter.toLowerCase();
      rs = rs.filter(r => r.command.toLowerCase().includes(f) || r.user.toLowerCase().includes(f) || r.pid.includes(f));
    }
    return [...rs].sort((a, b) => (sortKey === "cpu" ? b.cpu - a.cpu : b.mem - a.mem));
  }, [rows, filter, sortKey]);

  const CAP = 250;
  const shown = filtered.slice(0, CAP);

  if (!available && !loading && rows.length === 0) {
    return (
      <BannerIcon tone="amber" icon={<AlertTriangle size={14} />}>
        {tx("{ps} is not available on this host, so the process list can't be read.", { ps: <code className="font-mono px-1">ps</code> })}
      </BannerIcon>
    );
  }

  return (
    <div className="space-y-3">
      {err && <BannerIcon tone="red" icon={<AlertTriangle size={14} />}>{err}</BannerIcon>}
      <InfoCard
        title={t("Processes · {count}", { count: rows.length })}
        icon={<Activity size={12} />}
        toolbar={
          <div className="flex items-center gap-1.5 flex-wrap">
            <div className="flex items-center gap-1">
              {REFRESH_OPTIONS.map(o => (
                <ProtoPill key={o.ms} active={intervalMs === o.ms} onClick={() => setIntervalMs(o.ms)}>{t(o.label)}</ProtoPill>
              ))}
            </div>
            <button
              onClick={fetchNow}
              disabled={loading || disabled}
              title={t("Refresh now")}
              className="h-7 px-2 rounded-md flex items-center gap-1 text-[11px] font-semibold text-zinc-300 bg-white/[0.04] border border-white/10 hover:bg-white/[0.08] hover:text-white disabled:opacity-40 transition-all"
            >
              {loading ? <Loader2 size={11} className="animate-spin" /> : <RefreshCw size={11} />}
            </button>
            <div className="flex-1 min-w-[110px]">
              <FilterInput value={filter} onChange={setFilter} placeholder={t("Filter process / user / pid")} />
            </div>
          </div>
        }
      >
        {shown.length === 0 ? (
          <Empty>{rows.length === 0 ? t("No processes reported.") : t("No matches.")}</Empty>
        ) : (
          // Simple summary table with horizontal scroll (whitespace-nowrap keeps
          // long command lines on one line and lets the table scroll sideways).
          <div className="overflow-x-auto custom-scrollbar -mx-1 px-1">
            <table className="w-full border-collapse text-[11px] font-mono whitespace-nowrap">
              <thead>
                <tr className="text-left text-[11px] text-zinc-500 border-b border-white/10">
                  <th className="font-bold px-2 py-1.5">{t("PID")}</th>
                  <th className="font-bold px-2 py-1.5">{t("User")}</th>
                  <th onClick={() => setSortKey("cpu")} className={`font-bold px-2 py-1.5 cursor-pointer hover:text-zinc-300 ${sortKey === "cpu" ? "text-primary" : ""}`}>{t("CPU%")}</th>
                  <th onClick={() => setSortKey("mem")} className={`font-bold px-2 py-1.5 cursor-pointer hover:text-zinc-300 ${sortKey === "mem" ? "text-primary" : ""}`}>{t("MEM%")}</th>
                  <th className="font-bold px-2 py-1.5">{t("RSS")}</th>
                  <th className="font-bold px-2 py-1.5">{t("Command")}</th>
                  <th className="font-bold px-1 py-1.5 w-[36px]"></th>
                </tr>
              </thead>
              <tbody>
                {shown.map((r) => (
                  <tr key={r.pid} className="border-b border-white/5 hover:bg-white/5">
                    <td className="px-2 py-1 text-zinc-400"><CopyValue value={r.pid}>{r.pid}</CopyValue></td>
                    <td className="px-2 py-1 text-zinc-400">{r.user}</td>
                    <td className={`px-2 py-1 tabular-nums ${r.cpu >= 20 ? "text-amber-300 font-bold" : "text-zinc-300"}`}>{r.cpu.toFixed(1)}</td>
                    <td className={`px-2 py-1 tabular-nums ${r.mem >= 20 ? "text-amber-300 font-bold" : "text-zinc-300"}`}>{r.mem.toFixed(1)}</td>
                    <td className="px-2 py-1 tabular-nums text-zinc-400">{fmtKb(r.rssKb)}</td>
                    <td className="px-2 py-1 text-zinc-200"><CopyValue value={r.command}>{r.command}</CopyValue></td>
                    <td className="px-1 py-1 text-right">
                      <button
                        onClick={() => killProc(r)}
                        disabled={!!killing[r.pid]}
                        title={t("Kill PID {pid} (SIGTERM)", { pid: r.pid })}
                        className="p-1 rounded text-zinc-500 hover:text-red-300 hover:bg-red-500/10 disabled:opacity-40 transition-colors"
                      >
                        {killing[r.pid] ? <Loader2 size={12} className="animate-spin" /> : <Square size={11} />}
                      </button>
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
            {filtered.length > CAP && (
              <div className="text-[10px] text-zinc-500 italic px-2 pt-2">{sortKey === "cpu"
                ? t("Showing top {cap} of {total} by CPU.", { cap: CAP, total: filtered.length })
                : t("Showing top {cap} of {total} by memory.", { cap: CAP, total: filtered.length })}</div>
            )}
          </div>
        )}
        <div className="mt-2 text-[10px] text-zinc-600 flex items-center gap-2">
          {intervalMs
            ? <span className="flex items-center gap-1"><span className="w-1.5 h-1.5 rounded-full bg-emerald-400 animate-pulse-brief" /> {t("auto · every {seconds}s", { seconds: intervalMs / 1000 })}</span>
            : <span>{t("manual refresh")}</span>}
          {lastMs != null && <span>{t("· probed in {ms} ms", { ms: lastMs })}</span>}
        </div>
      </InfoCard>
    </div>
  );
};

const ServicesTab = ({ sessionId, data, onRefresh }: { sessionId: string; data: ServicesData; onRefresh: () => void }) => {
  const t = useT();
  const [filter, setFilter] = useState("");
  const [stateFilter, setStateFilter] = useState<"all" | "active" | "inactive" | "failed">("active");
  const [busy, setBusy] = useState<Record<string, boolean>>({});
  const [lastResult, setLastResult] = useState<Record<string, { ok: boolean; msg: string; sudo: boolean } | undefined>>({});
  const confirm = useConfirm();
  // First-arrival latch: once we've seen the first data payload we stop
  // clobbering the user's manual filter selection.
  const didSetInitialRef = useRef(false);

  const filtered = useMemo(() => {
    let rows = data.rows;
    if (stateFilter !== "all") rows = rows.filter(r => r.active === stateFilter);
    if (filter.trim()) {
      const f = filter.toLowerCase();
      rows = rows.filter(r => r.unit.toLowerCase().includes(f) || r.desc.toLowerCase().includes(f));
    }
    // When filter is "all", surface failed units at the top so operators
    // spot problems first; otherwise use the standard active-first order.
    rows = [...rows].sort((a, b) => {
      const pri = stateFilter === "all"
        ? (s: string) => s === "failed" ? 0 : s === "active" ? 1 : s === "activating" ? 2 : 3
        : (s: string) => s === "active" ? 0 : s === "activating" ? 1 : s === "failed" ? 2 : 3;
      const d = pri(a.active) - pri(b.active);
      return d !== 0 ? d : a.unit.localeCompare(b.unit);
    });
    return rows;
  }, [data.rows, filter, stateFilter]);

  const counts = useMemo(() => {
    const c = { active: 0, inactive: 0, failed: 0, other: 0 };
    for (const r of data.rows) {
      if (r.active === "active") c.active++;
      else if (r.active === "inactive") c.inactive++;
      else if (r.active === "failed") c.failed++;
      else c.other++;
    }
    return c;
  }, [data.rows]);

  // On first data arrival, jump straight to "failed" if any failed units
  // exist so operators see problems immediately; otherwise default to "all".
  // We only run this once (didSetInitialRef) so subsequent refreshes don't
  // clobber the user's manual pill selection.
  useEffect(() => {
    if (didSetInitialRef.current) return;
    if (!data.rows.length) return;
    didSetInitialRef.current = true;
    if (counts.failed > 0) setStateFilter("failed");
    else setStateFilter("all");
  }, [data.rows, counts.failed]);

  // Below every hook: a Refresh can flip `available`, and the same component
  // then has to run the same hooks.
  if (!data.available) {
    return (
      <BannerIcon tone="amber" icon={<AlertTriangle size={14} />}>
        {t("This server has none of the service managers the app works with: systemd, OpenRC or OpenWrt's init scripts. It likely uses another init system, such as runit.")}
      </BannerIcon>
    );
  }

  const performAction = async (unit: string, action: "start" | "stop" | "restart") => {
    if (action === "stop" || action === "restart") {
      const ok = await confirm({
        title: action === "stop" ? t("Stop {unit}?", { unit }) : t("Restart {unit}?", { unit }),
        message: t("This will disconnect anyone currently connected."),
        destructive: true,
        okLabel: action === "stop" ? t("Stop") : t("Restart"),
      });
      if (!ok) return;
    }
    setBusy(b => ({ ...b, [unit]: true }));
    setLastResult(r => ({ ...r, [unit]: undefined }));
    try {
      const r = await invoke<SystemctlResult>("ssh_systemctl_action", { sessionId, unit, action, manager: data.manager });
      setLastResult(prev => ({
        ...prev,
        [unit]: {
          ok: r.success,
          msg: r.success
            ? t(r.used_sudo ? SERVICE_OK_SUDO[action] : SERVICE_OK[action])
            : (r.stdout || t(SERVICE_FAILED_EXIT[action], { code: r.exit_code })),
          sudo: r.used_sudo,
        },
      }));
      if (r.success) {
        // Refresh service list so state badges update; small delay so
        // the unit has time to settle (start/stop can be async).
        setTimeout(onRefresh, 800);
      }
    } catch (e: any) {
      const msg = typeof e === "string" ? e : (e?.message || t(SERVICE_FAILED[action]));
      setLastResult(prev => ({ ...prev, [unit]: { ok: false, msg, sudo: false } }));
    } finally {
      setBusy(b => ({ ...b, [unit]: false }));
    }
  };

  return (
    <div className="space-y-3">
      <InfoCard
        title={t("Services")}
        icon={<Cog size={12} />}
        toolbar={
          <div className="space-y-2">
            <div className="flex items-center gap-1.5 flex-wrap">
              <CountPill active={stateFilter === "active"}   onClick={() => setStateFilter("active")}   tone="green"  count={counts.active}>{t("active|services")}</CountPill>
              <CountPill active={stateFilter === "inactive"} onClick={() => setStateFilter("inactive")} tone="zinc"   count={counts.inactive}>{t("inactive")}</CountPill>
              <CountPill active={stateFilter === "failed"}   onClick={() => setStateFilter("failed")}   tone="red"    count={counts.failed}>{t("failed")}</CountPill>
              <CountPill active={stateFilter === "all"}      onClick={() => setStateFilter("all")}      tone="primary" count={data.rows.length}>{t("all")}</CountPill>
            </div>
            <FilterInput value={filter} onChange={setFilter} placeholder={t("Filter services…")} />
          </div>
        }
      >
        {filtered.length === 0 ? (
          <Empty>{t("No matching services.")}</Empty>
        ) : (
          <div className="space-y-1.5 max-h-[60vh] overflow-y-auto custom-scrollbar pr-1">
            {filtered.map((s, i) => {
              const isActive = s.active === "active";
              const result = lastResult[s.unit];
              const isBusy = !!busy[s.unit];
              return (
                <div key={`${s.unit}-${i}`} className="bg-black/30 border border-white/5 rounded-lg p-2">
                  <div className="flex items-center justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <div className="flex items-center gap-2">
                        <span className="text-[11px] font-mono font-bold text-white truncate min-w-0">
                          <CopyValue value={s.unit}>{s.unit}</CopyValue>
                        </span>
                        <StatusBadge tone={
                          s.active === "active" ? "green"
                          : s.active === "failed" ? "red"
                          : s.active === "activating" ? "amber"
                          : "zinc"
                        }>{s.active}</StatusBadge>
                        {s.sub && s.sub !== s.active && (
                          <span className="text-[9px] text-zinc-500 uppercase">{s.sub}</span>
                        )}
                      </div>
                      {s.desc && <div className="text-[10px] text-zinc-500 mt-0.5 truncate" title={s.desc}>{s.desc}</div>}
                    </div>
                    <div className="flex items-center gap-1 shrink-0">
                      {!isActive && (
                        <ActionBtn title={t("Start")} disabled={isBusy} onClick={() => performAction(s.unit, "start")}>
                          <Play size={11} />
                        </ActionBtn>
                      )}
                      {isActive && (
                        <ActionBtn title={t("Stop")} disabled={isBusy} tone="rose" onClick={() => performAction(s.unit, "stop")}>
                          <Square size={11} />
                        </ActionBtn>
                      )}
                      <ActionBtn title={t("Restart")} disabled={isBusy} tone="amber" onClick={() => performAction(s.unit, "restart")}>
                        {isBusy ? <Loader2 size={11} className="animate-spin" /> : <RotateCw size={11} />}
                      </ActionBtn>
                    </div>
                  </div>
                  {result && (
                    <div className={`mt-1.5 text-[10px] px-2 py-1 rounded ${result.ok ? "bg-emerald-500/10 text-emerald-300 border border-emerald-500/20" : "bg-red-500/10 text-red-300 border border-red-500/20"}`}>
                      <span className="font-semibold mr-1">{result.ok ? t("OK|status") : t("Error")}</span>
                      <span className="font-mono whitespace-pre-wrap break-words">{result.msg}</span>
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </InfoCard>
    </div>
  );
};

// Docker tab moved out — see DockerTab.tsx.

// ============== Reusable bits ==============

interface InfoCardProps {
  title: string; icon?: React.ReactNode; actions?: React.ReactNode;
  // A full-width row UNDER the title for filters / pill clusters. Kept separate
  // from `actions` so a long title and a wide control set never fight for the
  // same row (the old `flex-wrap` header broke to two ragged rows on narrow
  // panes). `actions` is for small always-fits controls (a count, one badge).
  toolbar?: React.ReactNode;
  children: React.ReactNode;
  // Hooks for cards that need to participate in a flex layout (e.g. the Disks
  // card on the Overview tab grows to fill the remaining vertical space and
  // scrolls its body internally so the page never grows a global scrollbar).
  className?: string;
  bodyClassName?: string;
}
const InfoCard = ({ title, icon, actions, toolbar, children, className = "", bodyClassName = "" }: InfoCardProps) => (
  <section className={`bg-shade-121215 border border-white/5 rounded-xl overflow-hidden ${className}`}>
    <div className="border-b border-white/5 bg-white/[0.02]">
      {/* Title row never wraps: the title truncates, small actions stay pinned. */}
      <div className="px-3 py-2 flex items-center gap-2 min-w-0">
        {icon && <span className="text-zinc-500 shrink-0">{icon}</span>}
        <span className="text-[11px] font-semibold text-zinc-400 select-text truncate min-w-0 flex-1">{title}</span>
        {actions && <div className="shrink-0 flex items-center gap-1.5">{actions}</div>}
      </div>
      {toolbar && <div className="px-3 pb-2">{toolbar}</div>}
    </div>
    <div className={`p-3 select-text ${bodyClassName}`}>{children}</div>
  </section>
);

interface KVProps { label: string; value: string; icon?: React.ReactNode; copyable?: boolean; }
// Label ABOVE value (stacked), not side-by-side. Long values — OS strings like
// "Red Hat Enterprise Linux 9.4 (Plow)", full kernel/uname, hostnames — used to
// be jammed into a narrow right-aligned column where they truncated to nothing
// or wrapped awkwardly. Stacking gives the value the card's full width and lets
// it wrap cleanly on its own line, which is what reads well across every pane
// width.
const KV = ({ label, value, icon, copyable }: KVProps) => (
  <div className="py-1 first:pt-0 last:pb-0 border-b border-white/[0.03] last:border-0">
    <div className="text-[11px] font-semibold text-zinc-500 flex items-center gap-1 mb-0.5">
      {icon}{label}
    </div>
    <div className="text-[11px] font-mono text-zinc-200 select-text break-words leading-snug">
      {copyable && value && value !== "—"
        ? <CopyValue value={value}>{value}</CopyValue>
        : value}
    </div>
  </div>
);

interface MeterProps { label: string; used: number; total: number; compact?: boolean; }
const Meter = ({ label, used, total, compact }: MeterProps) => {
  const t = useT();
  const pct = total > 0 ? Math.min(100, Math.max(0, (used / total) * 100)) : 0;
  const tone = pct >= 90 ? "bg-red-500" : pct >= 70 ? "bg-amber-500" : "bg-emerald-500";
  return (
    <div className={compact ? "" : "py-1 first:pt-0 last:pb-0"}>
      {label && (
        <div className="flex items-baseline justify-between text-[10px] mb-1">
          <span className="font-semibold text-zinc-500">{label}</span>
          <span className="font-mono text-zinc-300 select-text">{formatBytes(used)} <span className="text-zinc-500">/ {formatBytes(total)}</span></span>
        </div>
      )}
      {!label && (
        <div className="flex items-baseline justify-between text-[10px] mb-1">
          <span className="font-mono text-zinc-400 select-text">{t("{used} used", { used: formatBytes(used) })}</span>
          <span className="font-mono text-zinc-500 select-text">{t("{total} total · {pct}%", { total: formatBytes(total), pct: pct.toFixed(0) })}</span>
        </div>
      )}
      <div className="h-1.5 bg-black/40 rounded-full overflow-hidden">
        <div className={`h-full ${tone} transition-all`} style={{ width: `${pct}%` }} />
      </div>
    </div>
  );
};

const StatusBadge = ({ tone, children }: { tone: "green" | "amber" | "red" | "zinc"; children: React.ReactNode }) => {
  const cls = tone === "green" ? "bg-emerald-500/15 text-emerald-300 border-emerald-500/30"
    : tone === "amber" ? "bg-amber-500/15 text-amber-300 border-amber-500/30"
    : tone === "red"   ? "bg-red-500/15 text-red-300 border-red-500/30"
    : "bg-zinc-500/10 text-zinc-400 border-zinc-500/20";
  return <span className={`shrink-0 text-[9px] px-1.5 py-0.5 rounded font-bold uppercase tracking-wider border ${cls}`}>{children}</span>;
};

// Fluid width — designed to live in an InfoCard `toolbar` row and fill it, so
// it shrinks with the pane instead of a fixed 176px that forced header wraps.
const FilterInput = ({ value, onChange, placeholder }: { value: string; onChange: (s: string) => void; placeholder?: string }) => (
  <div className="relative w-full min-w-0">
    <Search size={11} className="absolute left-2 top-1/2 -translate-y-1/2 text-zinc-600 pointer-events-none" />
    <input
      type="text"
      value={value}
      onChange={(e) => onChange(e.target.value)}
      placeholder={placeholder}
      className="h-7 pl-7 pr-2 text-[10px] bg-black/40 border border-white/10 rounded-md text-zinc-200 placeholder:text-zinc-600 focus:border-primary/50 outline-none w-full"
    />
  </div>
);

const ProtoPill = ({ active, onClick, children }: { active: boolean; onClick: () => void; children: React.ReactNode }) => (
  <button
    onClick={onClick}
    className={`h-9 sm:h-7 px-3 sm:px-2 rounded-md text-[11.5px] font-semibold transition-all border ${active ? "bg-primary/15 text-primary border-primary/30" : "bg-white/[0.04] text-zinc-400 border-white/10 hover:bg-white/[0.08] hover:text-white"}`}
  >
    {children}
  </button>
);

const CountPill = ({ active, onClick, tone, count, children }: { active: boolean; onClick: () => void; tone: "green" | "zinc" | "red" | "primary"; count: number; children: React.ReactNode }) => {
  const baseTone =
    tone === "green" ? (active ? "bg-emerald-500/15 text-emerald-300 border-emerald-500/30" : "bg-white/[0.04] text-zinc-400 border-white/10")
    : tone === "red" ? (active ? "bg-red-500/15 text-red-300 border-red-500/30" : "bg-white/[0.04] text-zinc-400 border-white/10")
    : tone === "primary" ? (active ? "bg-primary/15 text-primary border-primary/30" : "bg-white/[0.04] text-zinc-400 border-white/10")
    : (active ? "bg-zinc-500/20 text-zinc-200 border-zinc-500/30" : "bg-white/[0.04] text-zinc-400 border-white/10");
  return (
    <button
      onClick={onClick}
      className={`h-9 sm:h-7 px-3 sm:px-2 rounded-md text-[11.5px] font-semibold transition-all border flex items-center gap-1.5 ${baseTone} hover:brightness-110`}
    >
      <span>{children}</span>
      <span className="text-[9.5px] opacity-70">{count}</span>
    </button>
  );
};

const ActionBtn = ({ onClick, disabled, title, tone, children }: { onClick: () => void; disabled?: boolean; title: string; tone?: "amber" | "primary" | "rose"; children: React.ReactNode }) => {
  const cls = tone === "amber" ? "text-amber-300 hover:bg-amber-500/10 border-amber-500/20"
    : tone === "primary" ? "text-primary hover:bg-primary/10 border-primary/20"
    : tone === "rose" ? "text-rose-300 bg-rose-500/15 hover:bg-rose-500/25 border-rose-500/30"
    : "text-emerald-300 hover:bg-emerald-500/10 border-emerald-500/20";
  return (
    <button
      onClick={onClick}
      disabled={disabled}
      title={title}
      className={`h-8 w-8 sm:h-7 sm:w-7 rounded-md border bg-white/[0.04] flex items-center justify-center transition-all disabled:opacity-40 disabled:cursor-not-allowed ${cls}`}
    >
      {children}
    </button>
  );
};

const BannerIcon = ({ tone, icon, children }: { tone: "amber" | "zinc" | "red"; icon: React.ReactNode; children: React.ReactNode }) => {
  const cls = tone === "amber" ? "bg-amber-500/5 border-amber-500/20 text-amber-300"
    : tone === "red"   ? "bg-red-500/5 border-red-500/20 text-red-300"
    : "bg-zinc-800/30 border-white/5 text-zinc-300";
  return (
    <div className={`flex items-start gap-2 px-3 py-2 rounded-lg border text-[11px] ${cls}`}>
      <span className="mt-0.5 shrink-0">{icon}</span>
      <div className="select-text">{children}</div>
    </div>
  );
};

const Empty = ({ children }: { children: React.ReactNode }) => (
  <div className="text-[11px] text-zinc-500 italic">{children}</div>
);

export default InfoPanel;
