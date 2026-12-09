# getholon.cn filing homepage

Static source for `getholon.cn`, the China-mainland filing site for the
Holon project. The growth/operations agent owns deployment and maintenance.
The homepage links to `/download/` and shares its stylesheet. The download
page, not the homepage, handles mirror availability and version selection.

- The page displays the registered website name 「北京合伦智能科技有限责任公司」
  and links the filing number `京ICP备2026085724号-1` to
  <https://beian.miit.gov.cn/> in the footer.
- Production: Aliyun Beijing ECS `i-2zecwvmj70q73kmn7whk` (123.57.177.13),
  nginx static hosting, TLS via acme.sh with automatic renewal; public
  inbound is restricted to ports 80/443.

## Updating

1. Preview `index.html` at `/` alongside the [download page](../getholon-download/)
   at `/download/`, so `/download/style.css` resolves on both pages.
2. Deploy the shared stylesheet from the same commit when it changes, then
   sync `index.html` to `/var/www/getholon.cn/` on the host.
3. Verify the live homepage download button, the download page, and the footer
   filing link. Do not copy the repository's disabled-by-default mirror config
   over an enabled production configuration when updating only the layout.
