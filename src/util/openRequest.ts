/** The servers a name given with `submarine --connect` means: those called
 *  exactly so, else those called so in other upper and lower case, else those
 *  at that address. More than one when several fit equally well. */
export const serversCalled = <S extends { name?: string | null; host?: string | null }>(servers: S[], name: string): S[] => {
  const wanted = name.trim();
  const low = wanted.toLowerCase();
  const fits: ((s: S) => boolean)[] = [
    (s) => (s.name ?? "").trim() === wanted,
    (s) => (s.name ?? "").trim().toLowerCase() === low,
    (s) => (s.host ?? "").trim().toLowerCase() === low,
  ];
  if (!wanted) return [];
  for (const fit of fits) {
    const found = servers.filter(fit);
    if (found.length > 0) return found;
  }
  return [];
};
