const stableTag = /^v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)$/u;
const sha256 = /^[a-f0-9]{64}$/u;
const decoder = new TextDecoder("utf-8", { fatal: true });
// Buffer the entry so a failed/truncated transfer never reaches the shell.
const mirrorCliCommand = `(entry=$(curl -q -fsSL --max-redirs 0 https://getholon.cn/install.sh) && [ -n "$entry" ] && sh -c "$entry")`;

function requireValid(value) {
  if (!value) throw new Error("Invalid download configuration or release metadata");
}

function mirrorBase(value) {
  requireValid(typeof value === "string" && /^https?:\/\/[A-Za-z0-9.:[\]~_/-]+$/u.test(value));
  const url = new URL(value);
  requireValid(url.protocol === "https:" || url.hostname === "127.0.0.1");
  requireValid(/^\/[A-Za-z0-9.~_/-]*$/u.test(url.pathname));
  return url.href.replace(/\/+$/u, "");
}

async function get(url, cache = "default") {
  const response = await fetch(url, {
    cache,
    credentials: "omit",
    redirect: "error",
    signal: AbortSignal.timeout(10000),
  });
  requireValid(response.ok);
  return response;
}

function validTimestamp(value) {
  if (typeof value !== "string" ||
      !/^(?!0000)[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?Z$/u.test(value)) {
    return false;
  }
  const date = new Date(value);
  // Date can normalize out-of-range calendar days and 24:00 instead of rejecting them.
  return Number.isFinite(date.getTime()) && date.toISOString().slice(0, 19) === value.slice(0, 19);
}

function checkManifest(manifest, tag) {
  requireValid(manifest?.schema_version === 1 && manifest.tag === tag &&
    validTimestamp(manifest.published_at) && Array.isArray(manifest.assets));
  const dmg = `Holon-${tag.slice(1)}.dmg`;
  const android = `holon-android-${tag}`;
  // Exact, sorted v1 asset table from docs/release.md.
  const expected = [
    [dmg, "dmg", "macos", "universal"],
    [`${dmg}.sha256`, "checksum", "macos", "universal"],
    ["checksums.txt", "checksum", "any", "any"],
    [`${android}.apk`, "apk", "android", "any"],
    [`${android}.sha256`, "checksum", "android", "any"],
    ["holon-darwin-amd64.tar.gz", "cli", "macos", "amd64"],
    ["holon-darwin-arm64.tar.gz", "cli", "macos", "arm64"],
    ["holon-linux-amd64.tar.gz", "cli", "linux", "amd64"],
    ["install.sh", "installer", "any", "any"],
    ["install.sh.sha256", "checksum", "any", "any"],
  ];
  requireValid(manifest.assets.length === expected.length);
  expected.forEach(([name, kind, platform, arch], i) => {
    const asset = manifest.assets[i];
    requireValid(asset?.name === name && asset.kind === kind &&
      asset.platform === platform && asset.arch === arch &&
      Number.isSafeInteger(asset.size) && asset.size > 0 &&
      typeof asset.sha256 === "string" && sha256.test(asset.sha256));
  });
  return { dmg, android, installerDigest: manifest.assets.find(asset => asset.name === "install.sh").sha256 };
}

function installCommand(base, tag, digest) {
  return `sh <<'HOLON_INSTALL'
set -eu
dir=$(mktemp -d)
trap 'rm -rf "$dir"' 0
trap 'exit 1' HUP INT TERM
curl -q -fsS -o "$dir/install.sh" '${base}/${tag}/install.sh'
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum < "$dir/install.sh")
else
  actual=$(shasum -a 256 < "$dir/install.sh")
fi
if [ "\${actual%% *}" != '${digest}' ]; then
  printf '%s\\n' '安装脚本的 SHA-256 不匹配，已停止安装。' >&2
  exit 1
fi
HOLON_DOWNLOAD_BASE='${base}' sh "$dir/install.sh" --version '${tag}' --no-app
HOLON_INSTALL`;
}

export async function showDownloadPage(document, configUrl = new URL("./config.json", import.meta.url)) {
  const field = id => document.getElementById(id);
  const status = field("status");
  try {
    const config = await (await get(configUrl, "no-cache")).json();
    if (config?.mirror_base === null) {
      status.textContent = "镜像下载尚未启用。";
      return;
    }

    const mirror = mirrorBase(config?.mirror_base);
    const metadataBase = config.same_origin_metadata === true ? new URL(document.URL).origin : mirror;
    const pointer = await (await get(`${metadataBase}/releases/latest.json`, "no-cache")).json();
    requireValid(pointer?.schema_version === 1 && typeof pointer.tag === "string" &&
      stableTag.test(pointer.tag) && typeof pointer.manifest_sha256 === "string" &&
      sha256.test(pointer.manifest_sha256));

    const { tag } = pointer;
    const base = `${mirror}/releases/download`;
    const fixed = `${base}/${tag}`;
    const bytes = await (await get(`${metadataBase}/releases/download/${tag}/manifest.json`)).arrayBuffer();
    const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", bytes));
    const hex = Array.from(digest, byte => byte.toString(16).padStart(2, "0")).join("");
    requireValid(hex === pointer.manifest_sha256);
    const { dmg, android, installerDigest } = checkManifest(JSON.parse(decoder.decode(bytes)), tag);

    const command = installCommand(base, tag, installerDigest);
    const entry = field("mirror-cli-entry");
    const useEntry = config.mirror_cli_entry === true && entry;
    if (useEntry) {
      field("mirror-cli-command").textContent = mirrorCliCommand;
      field("command-link").href = "#mirror-cli-entry";
      field("locked-command-title").textContent = "高级选项：安装固定版本";
      entry.hidden = false;
    }
    field("release-title").textContent = `稳定版 ${tag}`;
    field("command").textContent = command;
    field("dmg").href = `${fixed}/${dmg}`;
    field("dmg-checksum").href = `${fixed}/${dmg}.sha256`;
    field("apk").href = `${fixed}/${android}.apk`;
    field("apk-checksum").href = `${fixed}/${android}.sha256`;
    field("copy").addEventListener("click", async () => {
      try {
        await navigator.clipboard.writeText(useEntry ? mirrorCliCommand : command);
        field("copy-status").textContent = "安装命令已复制。";
      } catch {
        field("copy-status").textContent = "无法访问剪贴板，请手动复制整段命令。";
      }
    });
    status.textContent = "已校验镜像版本清单。";
    field("release").hidden = false;
  } catch {
    status.textContent = "无法校验镜像版本信息，暂不提供镜像安装命令或下载链接。";
  }
}

if (typeof document !== "undefined") await showDownloadPage(document);
