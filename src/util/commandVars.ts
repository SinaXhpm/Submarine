// Values a Library command asks for each time it is run or pasted:
// `systemctl restart {{service}}`, or with a default `{{service:nginx}}`.
// They are part of the command's text, so they sync, export and import with it.
//
// Other tools write templates in double braces too, and a command that holds
// one has to reach them as it is: `docker ps --format '{{.Names}}'`,
// `{{json .}}`, `{{range .Mounts}}…{{end}}` (Go), `{{ inventory_hostname }}`
// (Jinja, written with spaces). So a variable is a name right after the
// braces, with nothing else but a default, and Go's words that stand alone
// are no names. (A command that needs `{{word}}` itself can still have it: the
// value typed for it goes in as it is, `{{word}}` included.)
const VARIABLE = /\{\{([\p{L}_][\p{L}\p{M}\p{N}_-]*)(?::([^{}\n]*))?\}\}/gu;
const GO_WORDS = new Set(["end", "else", "break", "continue"]);

export interface CommandVar {
  name: string;
  /** Null: there is none, and a value has to be typed. `{{name:}}` has an
      empty one, for a value that may be left out. */
  fallback: string | null;
}

const isVariable = (name: string, fallback: string | undefined) => fallback !== undefined || !GO_WORDS.has(name);

/** The variables in a command, each once, in the order they appear. One used
    more than once has the first default given for it. */
export function commandVars(command: string): CommandVar[] {
  const found = new Map<string, CommandVar>();
  for (const [, name, fallback] of command.matchAll(VARIABLE)) {
    if (!isVariable(name, fallback)) continue;
    const seen = found.get(name);
    if (!seen) found.set(name, { name, fallback: fallback ?? null });
    else if (seen.fallback === null && fallback !== undefined) seen.fallback = fallback;
  }
  return [...found.values()];
}

/** The command with `values` in place of its variables, as they were typed
    (nothing is quoted: a value may be several words, or a path with `~`). */
export function fillCommand(command: string, values: ReadonlyMap<string, string>): string {
  return command.replace(VARIABLE, (whole, name: string, fallback: string | undefined) =>
    isVariable(name, fallback) ? values.get(name) ?? whole : whole);
}

/** How a variable is written, for the hint under a command being edited. */
export const VARIABLE_EXAMPLE = "{{service:nginx}}";
