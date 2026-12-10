# Holon 中文下载页资源

下载页已合并到 [`getholon.cn` 首页](../getholon.cn/)，不依赖构建、字体 CDN
或第三方脚本。本目录挂载在 `/download/`，其中 `index.html` 仅用于兼容旧链接，
`style.css`、`download.mjs` 和 `config.json` 仍在原路径提供。
仓库中的 `config.json` 默认 `mirror_base: null`，不请求镜像、不提供
镜像链接或安装命令；用户仍可主动打开 GitHub Releases。

## 配置与启停

1. 记录静态包的 Git 提交 SHA，并在本目录用 `sha256sum -c SHA256SUMS`
   或 `shasum -a 256 -c SHA256SUMS` 校验源文件；按首页 README 部署两个
   HTML 文件，首次部署时将 `style.css`、`download.mjs` 与 `config.json`
   放到 `/download/`。设置正确的
   MIME 类型（包括 `.mjs` 为 JavaScript）；页面通过 HTTPS 提供，
   浏览器需支持 Web Crypto。使用 `Cache-Control: no-cache` 提供
   `index.html`、`config.json` 及未带版本的静态资源，以便更新或停用。
   若只更新页面布局，保留已经启用的生产 `config.json` 和元数据。
2. 真实镜像验收通过后，由负责部署的一方在**部署副本**内将
   `mirror_base` 设成镜像 HTTPS 基址，可带路径前缀，例如
   `https://mirror.example.invalid/holon`，不要附加 `/releases`。HTTP 仅允许
   回环地址用于本地夹具。元数据可用以下两种方式提供：
   - 默认从镜像读取。若页面与镜像不同源，为镜像的 `latest.json` 与
     `manifest.json` 响应配置对页面源的 `Access-Control-Allow-Origin`
     （页面不发送凭据）。如配置 CSP，`connect-src` 需允许页面源和镜像源。
   - 仅当部署副本设置布尔值 `"same_origin_metadata": true` 时，页面才向
     自身源的根路径 `/releases/latest.json` 与
     `/releases/download/<tag>/manifest.json` 请求元数据，即使页面部署在
     子路径。两个路由必须直接返回与镜像一致的原始 JSON 字节，不可重定向
     或重新序列化。此模式下 `connect-src 'self'` 即可满足下载页的请求；
     固定版本安装命令和 DMG、APK 及各自校验文件的四条直链仍使用 `mirror_base`。
     元数据读取或校验失败时不回退到镜像。删除该项或将其设为 `false`
     即恢复从镜像读取元数据。
3. 停用时将部署副本的 `mirror_base` 改回 `null`（即使仍设置同源元数据），
   让页面与配置缓存重新验证。在新浏览器会话确认不再请求元数据，也不再显示
   下载链接和安装命令。停用页面不会撤销已复制的命令；不要以覆盖固定版文件
   的方式停用。

## 版本和摘要

镜像契约见 [Release Mirror](../../docs/release.md#stable-release-mirror-contract)。
页面只认 `releases/latest.json` 中的稳定版 tag 和 `manifest_sha256`，
核对固定版 `manifest.json` 的**原始字节** SHA-256、schema、tag 与必需资产
后才显示当前版本。DMG、APK 与各自的 SHA-256 文件指向同一固定版本，
保持原始文件不变。校验失败时不显示镜像命令或链接，也不自动切源。

固定版本命令先将原始 `install.sh` 保存至临时文件，核对清单中的脚本 SHA-256，
再传入 `HOLON_DOWNLOAD_BASE=<镜像基址>/releases/download`、
`--version <tag>` 和 `--no-app`。安装时不再读取 `latest.json`；在指针切换
前复制的命令仍固定在原版本。出于摘要可信性的考虑，页面不接受任意旧 tag。

生产入口 `/install.sh` 部署并验收后，才在部署副本的 `config.json` 设置
布尔值 `"mirror_cli_entry": true`（默认关闭）。启用后页面默认复制一行命令，
固定版本命令仍在高级选项。一行命令通过 `dl.getholon.cn` 解析**执行时**的稳定版，
不使用页面的同源元数据，也不受页面显示的 tag 影响。入口只读一次指针并锁定该 tag，
逐级校验清单和脚本；脚本随后使用同版本 `checksums.txt` 校验 CLI 包。该入口不跟随
重定向，不回退 GitHub，需要系统 `sh`、`curl`、带 `JSON::PP` 的 Perl、`tar` 和
`sha256sum` 或 `shasum`。没有 Perl 的环境仍可使用不依赖 Perl 的固定版本命令。
部署与回滚顺序见[首页 README](../getholon.cn/README.md)。

**启用前必须用实际 CDN 和中国大陆网络验收。** 确认页面和镜像使用 HTTPS；
镜像元数据、脚本、校验文件及各安装包直接响应，不跳转到境外或其他下载源；
验证固定版对象不可覆盖、指针可重验证、404 不缓存；将实际 CDN 下发的
各资产 SHA-256 与原始发布资产及锁定清单逐项比较。记录页面提交 SHA、
镜像 tag 和 `manifest_sha256` 作为验收证据。

摘要链以受信镜像指针为起点，不是独立的发布签名。原始 `install.sh` 仍使用
同版本 `checksums.txt` 验证 CLI 包；固定版本命令沿用其重定向行为。
原安装器不会按清单逐请求固定包或校验文件的摘要。若镜像同时被替换包和校验文件，原安装器
无法识别。该风险依赖固定对象不可覆盖、同步读回核验和单一指针写入身份
来缓解。夹具的出站限制不是生产 CDN 的安全证明。

## 离线验证

从仓库根目录运行（Node.js 24 和上述系统工具；不安装 npm 依赖）：

```sh
sh -n deploy/getholon.cn/install.sh
node --test tests/download_page_test.mjs
```

夹具用临时 HOME 和可执行的模拟发行包运行实际入口和未修改的原安装脚本。页面逻辑通过
回环源验证镜像和页面同源两种元数据路径；安装请求经过只响应固定夹具路由、
从不转发的回环代理。测试记录重定向及拒绝的目的地址。默认 GitHub 路由也
只重映射到回环夹具，不访问 GitHub。真实发行资产、签名和生产部署不在
此夹具覆盖范围内。
