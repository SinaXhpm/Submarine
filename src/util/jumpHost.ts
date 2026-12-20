// The jump host an imported list names, as one of the saved servers.

export type JumpCandidate = { id: number; name: string; host: string; port: number; username: string | null; protocol: string | null };

const bare = (host: string) => host.trim().replace(/^\[(.*)\]$/, "$1").toLowerCase();

/** The saved SSH server that `spec` names: `[user@]host[:port]`, the host a
 *  server's name or its address, as in ProxyJump. Null when none does, when
 *  more than one could be meant, or when it's a chain of them (a server here
 *  goes through one). */
export function jumpHostNamed(spec: string, servers: JumpCandidate[]): JumpCandidate | null {
  const m = /^(?:ssh:\/\/)?(?:(.+)@)?(\[[^\]]+\]|[^:]+|[^[\]]*:[^[\]]*:[^[\]]*)(?::(\d+))?\/?$/.exec(spec.trim());
  if (!m || spec.includes(",")) return null;
  const [, user, host, port] = m;
  const fits = servers.filter((s) =>
    (s.protocol ?? "ssh") === "ssh"
    && (s.name.toLowerCase() === host.toLowerCase() || bare(s.host) === bare(host))
    && (!port || s.port === Number(port))
    && (!user || !s.username || s.username === user));
  // The one of that name before the ones at that address.
  const named = fits.filter((s) => s.name.toLowerCase() === host.toLowerCase());
  const left = named.length > 0 ? named : fits;
  return left.length === 1 ? left[0] : null;
}
