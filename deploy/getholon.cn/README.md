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
