# getholon.cn filing homepage

Static source for `getholon.cn`, the China-mainland filing site for the
Holon project. The growth/operations agent owns deployment and maintenance.

- The page displays the registered website name 「北京合伦智能科技有限责任公司」
  and links the filing number `京ICP备2026085724号-1` to
  <https://beian.miit.gov.cn/> in the footer.
- Until the mainland download source passes real-network verification, the
  page must not publish any download link or install command.
- Production: Aliyun Beijing ECS `i-2zecwvmj70q73kmn7whk` (123.57.177.13),
  nginx static hosting, TLS via acme.sh with automatic renewal; public
  inbound is restricted to ports 80/443.

## Updating

1. Edit `index.html` in this directory and preview locally.
2. Sync `index.html` to `/var/www/getholon.cn/` on the host.
3. Verify the live page and the footer filing link.
