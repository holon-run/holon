import { Plug } from "lucide-react";

import { isBuiltinProviderId, providerPresentation } from "../../lib/model-presentation";

const iconModules = import.meta.glob("../../assets/provider-icons/*.svg", {
  eager: true,
  import: "default",
}) as Record<string, string>;

const iconUrlByKey = new Map<string, string>(
  Object.entries(iconModules).map(([path, url]) => {
    const basename = path.split("/").pop()?.replace(/\.svg$/, "") ?? "";
    return [basename, url];
  }),
);

function providerMonogram(label: string): string {
  const cleaned = label.replace(/·.*$/, "").trim();
  const words = cleaned.split(/[\s_-]+/).filter(Boolean);
  if (words.length >= 2) {
    return `${words[0][0] ?? ""}${words[1][0] ?? ""}`.toUpperCase();
  }
  return cleaned.slice(0, 2).toUpperCase() || "?";
}

interface ProviderLogoProps {
  providerId: string;
  size?: "sm" | "md" | "lg";
  className?: string;
}

export function ProviderLogo({ providerId, size = "md", className }: ProviderLogoProps) {
  const presentation = providerPresentation(providerId);
  const iconUrl = presentation.iconKey ? iconUrlByKey.get(presentation.iconKey) : undefined;
  const isCustom = !isBuiltinProviderId(providerId);
  const classes = ["provider-logo", `provider-logo-${size}`, className].filter(Boolean).join(" ");

  if (iconUrl) {
    return (
      <span className={classes} aria-hidden="true">
        <img src={iconUrl} alt="" loading="lazy" decoding="async" />
      </span>
    );
  }

  if (isCustom) {
    return (
      <span className={`${classes} is-custom`} aria-hidden="true">
        <Plug size={size === "lg" ? 17 : size === "sm" ? 13 : 15} />
      </span>
    );
  }

  return (
    <span className={`${classes} is-monogram`} aria-hidden="true">
      {providerMonogram(presentation.name)}
    </span>
  );
}
