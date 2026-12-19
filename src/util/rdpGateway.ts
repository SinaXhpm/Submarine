// An RDP server's RD Gateway (#475): the built-in client reaches the server
// through Microsoft's Remote Desktop Gateway, over HTTPS (rdp_gateway.rs). The
// address is synced with the server, like the rest of its route.

/** What is wrong with a gateway address, or null when it can be saved (empty
 *  is no gateway). The same rule as `rdp_gateway::normalize`, which has the
 *  last word: a host name or address and a port if it isn't 443; an
 *  `https://` in front and a `/` at the end, as copied from a browser, are
 *  fine. */
export function rdpGatewayProblem(address: string): string | null {
  let a = address.trim();
  if (!a) return null;
  if (/^https:\/\//i.test(a)) a = a.slice("https://".length);
  if (a.endsWith("/")) a = a.slice(0, -1);
  let host = a;
  let port: string | null = null;
  const v6 = /^\[([0-9a-fA-F:.]+)\](?::(\d+))?$/.exec(a);
  if (v6) {
    host = v6[1];
    port = v6[2] ?? null;
  } else if (!/^[0-9a-fA-F:]+$/.test(a) || (a.match(/:/g) ?? []).length < 2) {
    const at = a.lastIndexOf(":");
    if (at >= 0) {
      host = a.slice(0, at);
      port = a.slice(at + 1);
    }
  }
  const portOk = port === null || (/^\d{1,5}$/.test(port) && Number(port) >= 1 && Number(port) <= 65535);
  const hostOk = v6 || /:/.test(host) || (/^[A-Za-z0-9._-]{1,253}$/.test(host) && !host.startsWith("-"));
  return portOk && hostOk ? null : "bad";
}
