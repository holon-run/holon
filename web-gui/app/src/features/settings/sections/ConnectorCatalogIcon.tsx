import { useEffect, useRef, useState } from "react";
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
  const objectUrlRef = useRef<string | null>(null);

  useEffect(() => {
    const revokeObjectUrl = () => {
      if (objectUrlRef.current) {
        URL.revokeObjectURL(objectUrlRef.current);
        objectUrlRef.current = null;
      }
    };
    if (!hasIcon) {
      revokeObjectUrl();
      setIconUrl(null);
      return;
    }
    const controller = new AbortController();
    let alive = true;
    client
      .getConnectorCatalogIcon(connectorId, { signal: controller.signal })
      .then(({ blob }) => {
        if (!alive) return;
        revokeObjectUrl();
        const objectUrl = URL.createObjectURL(blob);
        objectUrlRef.current = objectUrl;
        setIconUrl(objectUrl);
      })
      .catch(() => {
        if (alive) setIconUrl(null);
      });
    return () => {
      alive = false;
      controller.abort();
      revokeObjectUrl();
    };
  }, [client, connectorId, hasIcon]);

  const handleImageError = () => {
    if (objectUrlRef.current) {
      URL.revokeObjectURL(objectUrlRef.current);
      objectUrlRef.current = null;
    }
    setIconUrl(null);
  };

  return (
    <span
      className={`connector-icon-tile ${iconUrl ? "has-icon" : isMcpStdio ? "is-mcp" : "is-openapi"}`}
      aria-hidden="true"
    >
      {iconUrl ? (
        <img
          className="connector-service-icon"
          src={iconUrl}
          alt=""
          width={size}
          height={size}
          draggable={false}
          onError={handleImageError}
        />
      ) : isMcpStdio ? (
        <Terminal size={size} />
      ) : (
        <Globe size={size} />
      )}
    </span>
  );
}
