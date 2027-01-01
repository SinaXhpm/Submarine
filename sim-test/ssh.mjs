// A small SSH server for the app to connect to: 40 lines, a prompt, and it types back what it
// gets. It notes every terminal size it is told, and every key.
import { createRequire } from "node:module";
export function startSsh({ port, hostKey, modules }) {
  const { Server } = createRequire(modules + "/")("ssh2");
  const seen = { logins: 0, shells: 0, sizes: [], keys: "", closed: 0 };
  const server = new Server({ hostKeys: [hostKey] }, (c) => {
    c.on("authentication", (a) => (a.method === "password" && a.username === "deploy" && a.password === "simtest" ? a.accept() : a.reject(["password"])));
    c.on("ready", () => { seen.logins++; c.on("session", (accept) => {
      const s = accept();
      s.on("pty", (ok, no, i) => { seen.sizes.push([i.cols, i.rows]); ok?.(); });
      s.on("window-change", (ok, no, i) => { seen.sizes.push([i.cols, i.rows]); ok?.(); });
      s.on("env", (ok) => ok?.());
      s.on("exec", (ok) => { const st = ok(); st.exit(0); st.end(); });
      s.on("shell", (ok) => {
        const st = ok(); seen.shells++;
        st.write(Array.from({ length: 40 }, (_, k) => `line ${k} some output from the server`).join("\r\n") + "\r\ndeploy@web:~$ ");
        st.on("data", (d) => { const t = d.toString(); seen.keys += t; st.write(t === "\r" ? "\r\ndeploy@web:~$ " : t === "\x7f" ? "\b \b" : t); });
      });
    }); });
    c.on("error", () => {}); c.on("close", () => { seen.closed++; });
  });
  return new Promise((r) => server.listen(port, "127.0.0.1", () => r({ seen, stop: () => server.close() })));
}
