# getholon.cn download and filing homepage

Static source for `getholon.cn`, the China-mainland filing site for the
Holon project. The growth/operations agent owns deployment and maintenance.
The homepage is the download page. The old `/download/` page redirects
browsers to `/` and provides a fallback link.

- The page displays the registered website name 「北京合伦智能科技有限责任公司」
  and links the filing number `京ICP备2026085724号-1` to
  <https://beian.miit.gov.cn/> in the footer.
- Production: Aliyun Beijing ECS `i-2zecwvmj70q73kmn7whk` (123.57.177.13),
  nginx static hosting, TLS via acme.sh with automatic renewal; public
  inbound is restricted to ports 80/443.

## Updating

1. Preview `index.html` at `/` and mount the [download assets](../getholon-download/)
   at `/download/`. The page loads its module and stylesheet from that path.
2. Deploy this `index.html` to `/var/www/getholon.cn/index.html` first,
   then deploy the compatibility page to `/var/www/getholon-download/index.html`.
   Do not copy the repository's disabled-by-default mirror config over an
   enabled production configuration when updating only the layout.
3. Verify the `/download/` redirect in a browser and the download buttons,
   GitHub fallback, and filing link on `/`.

## CLI entry rollout

The growth/operations owner enables the entry separately from the page rollout:

1. Publish `install.sh` from this directory as `/var/www/getholon.cn/install.sh`
   (not under `/download/`). Serve its unchanged bytes over HTTPS as
   `text/plain; charset=utf-8`, with `Cache-Control: no-cache` and no redirect.
   The entry uses `https://dl.getholon.cn`; it does not read page config or
   auto-select a source.
2. Before enabling the page option, verify `/install.sh` returns HTTP 200 and
   matches the deployed commit. Complete the real mirror checks in
   [the download-assets guide](../getholon-download/README.md), including
   running the one-line command on Linux and macOS with GitHub blocked.
   Verify `holon --version` against the stable pointer and that no `Holon.app`
   was installed.
3. Only then add `"mirror_cli_entry": true` to the **deployed**
   `/download/config.json`, preserving the existing mirror and metadata
   fields. Confirm the page copies the one-liner by default and the fixed-version
   command is still available in advanced options. To roll back, turn this
   flag off and verify the page refreshes before removing `/install.sh`.
   Already copied commands are unaffected by the flag.
