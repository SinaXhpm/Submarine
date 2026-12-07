// Text a program on the server copies with OSC 52 (tmux, Vim, Neovim): the
// clipboards it names, then the text in base64. A read ("?") gets no answer.

/** The text in an OSC 52 sequence's data ("" for none). */
export function parseOsc52(data: string): string {
  const at = data.indexOf(";");
  const base64 = at < 0 ? "" : data.slice(at + 1);
  if (!base64 || base64 === "?") return "";
  try {
    return new TextDecoder().decode(Uint8Array.from(atob(base64), (c) => c.charCodeAt(0)));
  } catch {
    return "";
  }
}
