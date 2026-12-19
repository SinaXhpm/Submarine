// The glyph a server or a folder can be given, in place of the one it gets by
// itself (a server's kind of connection, a folder's plain folder). One set for
// both, so a folder can wear the glyph of what is inside it.
//
// A choice is stored as its key, not as an index: a version that doesn't know
// a key shows the glyph it always did (see `nodeIcon`), so a record synced from
// a newer version is never drawn as the wrong thing.
import { Bot, Briefcase, Building2, Code, Container, Cpu, Database, FlaskConical, GitBranch, Globe, HardDrive, Home, Key, Layers, Lock, Monitor, Network, Package, Rocket, Router, Server, Shield, Smartphone, Star, Terminal, Users, Wifi, Wrench, Zap, Archive, Cloud } from "lucide-react";
import { tk } from "../i18n";

export type NodeIconId = string;
/** A lucide glyph (the library has no type of its own to import). */
export type Glyph = typeof Server;
export type NodeIcon = { key: NodeIconId; name: string; Icon: Glyph };

// Thirty-one, which with the picker's "Default" cell at the head makes four
// rows of eight. Kept in that order: machines, the network, what is locked,
// what is built, and where it is.
export const NODE_ICONS: NodeIcon[] = [
  { key: "server", name: tk("Server"), Icon: Server },
  { key: "cloud", name: tk("Cloud"), Icon: Cloud },
  { key: "database", name: tk("Database"), Icon: Database },
  { key: "hard-drive", name: tk("Disk"), Icon: HardDrive },
  { key: "container", name: tk("Container"), Icon: Container },
  { key: "cpu", name: tk("Chip"), Icon: Cpu },
  { key: "monitor", name: tk("Screen"), Icon: Monitor },
  { key: "phone", name: tk("Phone"), Icon: Smartphone },

  { key: "network", name: tk("Network"), Icon: Network },
  { key: "router", name: tk("Router"), Icon: Router },
  { key: "wifi", name: tk("Wi-Fi"), Icon: Wifi },
  { key: "globe", name: tk("Globe"), Icon: Globe },
  { key: "zap", name: tk("Power"), Icon: Zap },
  { key: "shield", name: tk("Shield"), Icon: Shield },
  { key: "lock", name: tk("Lock"), Icon: Lock },
  { key: "key", name: tk("Key"), Icon: Key },

  { key: "terminal", name: tk("Terminal"), Icon: Terminal },
  { key: "code", name: tk("Code"), Icon: Code },
  { key: "git", name: tk("Branch"), Icon: GitBranch },
  { key: "package", name: tk("Package"), Icon: Package },
  { key: "layers", name: tk("Layers"), Icon: Layers },
  { key: "bot", name: tk("Robot"), Icon: Bot },
  { key: "flask", name: tk("Flask"), Icon: FlaskConical },

  { key: "wrench", name: tk("Spanner"), Icon: Wrench },
  { key: "rocket", name: tk("Rocket"), Icon: Rocket },
  { key: "archive", name: tk("Archive"), Icon: Archive },
  { key: "star", name: tk("Star"), Icon: Star },
  { key: "home", name: tk("Home"), Icon: Home },
  { key: "building", name: tk("Office"), Icon: Building2 },
  { key: "briefcase", name: tk("Work"), Icon: Briefcase },
  { key: "users", name: tk("Team"), Icon: Users },
];

const BY_KEY = new Map(NODE_ICONS.map((i) => [i.key, i]));

/** The glyph this icon names, or null to leave the one the thing has by itself. */
export function nodeIcon(icon: string | null | undefined): Glyph | null {
  return BY_KEY.get((icon || "").trim().toLowerCase())?.Icon ?? null;
}
