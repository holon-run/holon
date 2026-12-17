import type { ConnectorHttpAuth } from "../../../runtime/types";

export function PackageHttpMapping({ auth }: { auth?: ConnectorHttpAuth }) {
  if (!auth?.headers.length) return null;
  return (
    <div className="settings-section-stack">
      {auth.headers.map(({ name, template }) => (
        <code key={name}>{name}: {template}</code>
      ))}
    </div>
  );
}
