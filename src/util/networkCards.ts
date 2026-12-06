// A server's network card (src-tauri/src/netcard.rs): which of this device's
// network cards (Wi-Fi, Ethernet, mobile data, a VPN's adapter) its connections
// leave by. This device's own choice: the backend keeps it by the server's sync
// id and never syncs it, since a card belongs to one device. None is Automatic:
// the system picks the way, as for any program.
import { invoke } from "@tauri-apps/api/core";
import { tk } from "../i18n";
import { IS_MOBILE } from "./platform";

/** A card as the backend lists it (`netcard::Card`). */
export interface NetworkCard {
  /** What a choice keeps: an adapter's GUID (Windows), an interface's name
   *  (Linux, macOS, iOS), a kind of network (Android). */
  id: string;
  /** What the system calls it: "Wi-Fi", "Ethernet 2", "en0". */
  name: string;
  /** The adapter's description (Windows), the interface (Android). */
  detail: string;
  kind: NetworkCardKind;
  /** IPv4 first. */
  addresses: string[];
}

export type NetworkCardKind = "" | "wifi" | "ethernet" | "cellular" | "vpn" | "bluetooth" | "usb" | "other";

/** A server's choice as kept (`netcard::Choice`): the card's id, and the name
 *  it had when chosen, shown while the card isn't there. */
export interface NetworkCardChoice {
  id: string;
  name: string;
}

/** The kinds of link, as the form names them. */
export const NETWORK_CARD_KINDS: Record<Exclude<NetworkCardKind, "">, string> = {
  wifi: tk("Wi-Fi"),
  ethernet: tk("Ethernet"),
  cellular: tk("Mobile data"),
  vpn: tk("VPN"),
  bluetooth: tk("Bluetooth"),
  usb: tk("USB"),
  other: tk("Other network"),
};

export const listNetworkCards = () => invoke<NetworkCard[]>("network_cards");

export const readServerNetworkCard = (id: number) =>
  invoke<NetworkCardChoice | null>("get_server_network_card", { id });

export const writeServerNetworkCard = (id: number, card: NetworkCardChoice | null, persist?: boolean) =>
  invoke<void>("set_server_network_card", { id, card, persist });

/** What a card is called in the form: the system's name for it; on a phone or
 *  tablet its kind, with the interface ("Wi-Fi (wlan0)"), since the names there
 *  are only interface names. `t` translates a kind. */
export function networkCardLabel(card: Pick<NetworkCard, "name" | "detail" | "kind">, t: (key: string) => string): string {
  const kind = card.kind ? t(NETWORK_CARD_KINDS[card.kind]) : "";
  if (!IS_MOBILE || !kind) return card.name;
  const iface = card.detail || (card.name !== kind ? card.name : "");
  return iface && iface !== kind ? `${kind} (${iface})` : kind;
}

/** The choice that keeps `card`. */
export function networkCardChoice(card: NetworkCard, t: (key: string) => string): NetworkCardChoice {
  return { id: card.id, name: networkCardLabel(card, t) };
}
