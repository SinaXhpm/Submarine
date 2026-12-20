// A server's row (get_servers), as its form fills from it and Save writes it
// back (DesktopApp's onSave).

// What the form shows or saves. Not the stamp: another place in the list, or a
// password saved at a login, makes a new one and is kept by the save.
const FORM_FIELDS = [
  "name", "host", "port", "username", "credential_id", "folder_id", "key_id", "jump_host_id",
  "auth_type", "protocol", "proxy_type", "proxy_host", "proxy_port", "serial", "start_dir", "rdp_gateway", "rdp_gateway_credential_id",
  "tunnels", "mirrors", "autostart", "auto_open", "color", "icon", "notes", "run_on_connect", "run_on_connect_every",
];

/** Whether two states of a server's row have the same in every field its form has. */
export function sameServerFields(a: Record<string, unknown>, b: Record<string, unknown>): boolean {
  return FORM_FIELDS.every((field) => JSON.stringify(a[field] ?? null) === JSON.stringify(b[field] ?? null));
}
