import { useEffect, useState } from "react";
import { Globe, Terminal } from "lucide-react";

import type { createRuntimeClient } from "../../../runtime/client";

interface ConnectorCatalogIconProps {
  client: ReturnType<typeof createRuntimeClient>;
  connectorId: string;
  hasIcon: boolean;
  isMcpStdio: boolean;
  size?: number;
}

/**
 * Catalog-level service logo with the protocol glyph as a graceful fallback.
 * The PNG is fetched through the authenticated runtime client so remote token
 * connections work without exposing the control token to an image URL.
 */
export function ConnectorCatalogIcon({
  client,
  connectorId,
  hasIcon,
  isMcpStdio,
  size = 17,
}: ConnectorCatalogIconProps) {
  const [iconUrl, setIconUrl] = useState<string | null>(null);

  useEffect(() => {
    if (!hasIcon) {
      setIconUrl(null);
      return;
    }
    const controller = new AbortController();
    let alive = true;
    let objectUrl: string | null = null;
    client
      .getConnectorCatalogIcon(connectorId, { signal: controller.signal })
      .then(({ blob }) => {
        if (!alive) return;
        objectUrl = URL.createObjectURL(blob);
        setIconUrl(objectUrl);
      })
      .catch(() => {
        if (alive) setIconUrl(null);
      });
    return () => {
      alive = false;
      controller.abort();
      if (objectUrl) URL.revokeObjectURL(objectUrl);
    };
  }, [client, connectorId, hasIcon]);

  return (
    <span
      className={`connector-icon-tile ${iconUrl ? "has-icon" : isMcpStdio ? "is-mcp" : "is-openapi"}`}
      aria-hidden="true"
    >
      {iconUrl ? (
        <img className="connector-service-icon" src={iconUrl} alt="" width={size} height={size} draggable={false} />
      ) : isMcpStdio ? (
        <Terminal size={size} />
      ) : (
        <Globe size={size} />
      )}
    </span>
  );
}
