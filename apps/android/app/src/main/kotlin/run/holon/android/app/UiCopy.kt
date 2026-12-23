package run.holon.android.app

import android.annotation.SuppressLint
import android.content.Context
import androidx.core.content.edit
import java.util.Locale

/**
 * Holds only applicationContext and is retained for the app lifetime, so the StaticFieldLeak warning is a false positive.
 * Source-keyed copy keeps the existing Compose call sites small while this client gains i18n.
 * Only app-authored UI strings call [ui]; Agent messages, briefs, tool output and file contents do not.
 */
@SuppressLint("StaticFieldLeak")
internal object UiCopy {
    private const val PREFS = "holon_ui_language"
    private const val LANGUAGE = "language"

    @Volatile private var systemLanguage = Locale.getDefault().language
    @Volatile private var preferredLanguage: String? = null
    @Volatile private var resourcesContext: Context? = null

    fun initialize(context: Context) {
        resourcesContext = context.applicationContext
        systemLanguage = context.resources.configuration.locales[0].language
        preferredLanguage = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getString(LANGUAGE, null)
    }

    fun preference(): String? = preferredLanguage

    fun effectiveLanguage(): String = preferredLanguage ?: systemLanguage

    fun select(context: Context, language: String?) {
        require(language == null || language == "en" || language == "zh")
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).edit {
            if (language == null) remove(LANGUAGE) else putString(LANGUAGE, language)
        }
        preferredLanguage = language
    }

    fun text(source: String): String {
        val language = effectiveLanguage()
        val resource = coreCopyResources[source]
        val context = resourcesContext
        if (resource != null && context != null) {
            val configuration = android.content.res.Configuration(context.resources.configuration)
            configuration.setLocale(Locale.forLanguageTag(if (language.startsWith("zh")) "zh" else "en"))
            return context.createConfigurationContext(configuration).getString(resource)
        }
        return translate(source, language)
    }

    // Compatibility keys at existing call sites; new core copy uses stable resource IDs.
    private val coreCopyResources = mapOf(
        "正在恢复 Holon…" to R.string.connection_restoring,
        "连接 Holon" to R.string.connection_title,
        "Holon 地址" to R.string.connection_address,
        "访问令牌（token）" to R.string.connection_token,
        "登录后只保存可撤销的会话，不保存原始令牌" to R.string.connection_session_policy,
        "登录已失效，请重新登录" to R.string.session_expired,
        "当前离线，显示上次同步内容" to R.string.connection_offline_cache,
        "发送中" to R.string.outbox_sending,
        "已接收" to R.string.outbox_received,
        "结果未知" to R.string.outbox_unknown,
        "发送失败" to R.string.outbox_failed,
        "再按一次返回桌面" to R.string.navigation_exit_again,
        "后台消息" to R.string.pending_background,
        "点击消息查看详情" to R.string.pending_details_hint,
        "暂无消息预览" to R.string.pending_no_preview,
        "消息详情" to R.string.pending_details,
        "排队中" to R.string.pending_queued,
        "已展开" to R.string.pending_expanded,
        "已折叠" to R.string.pending_collapsed,
        "展开消息" to R.string.pending_expand,
        "收起消息" to R.string.pending_collapse,
        "删除网络" to R.string.network_delete,
        "删除此网络？" to R.string.network_delete_title,
        "此网络的本机配置、登录凭据、缓存、草稿、待发送消息和附件及诊断记录会被清除。远端主机和已发送的工作不受影响。" to R.string.network_delete_warning,
        "这是当前网络。删除后将断开连接并返回登录页，不会自动连接其他网络。" to R.string.network_delete_current_warning,
        "正在删除网络…" to R.string.network_deleting,
        "网络已删除" to R.string.network_deleted,
    )

    internal fun translate(source: String, language: String): String {
        if (language.startsWith("zh", ignoreCase = true)) return chineseTerminology[source] ?: source
        return english[source] ?: dynamicEnglish(source) ?: source
    }

    private val chineseTerminology = mapOf(
        "Agents" to "智能体",
        "App" to "应用",
        "BLOCKED" to "受阻",
        "Runtime" to "运行时",
        "WORK ITEM" to "工作项",
        "工作记录" to "工作项",
        "工作详情" to "工作项详情",
        "还没有工作记录" to "还没有工作项",
        "当前筛选没有工作记录" to "当前筛选没有工作项",
        "加载更多工作记录" to "加载更多工作项",
        "返回工作列表" to "返回工作项",
        "查看工作详情" to "查看工作项",
    )

    private val english: Map<String, String> =
        """
        已停止|Stopped
        需要回应|Needs input
        运行中|Running
        就绪|Ready
        未知状态|Unknown
        删除中|Deleting
        会话|Conversation
        发现 Holon 新版本|A Holon update is available
        通过 Google Play 下载并安装更新。|Download and install the update through Google Play.
        下载后将校验安装包，再由系统确认安装。|The download will be verified before Android asks you to confirm installation.
        更新|Update
        通过 Google Play 检查新版本。|Check Google Play for updates.
        可从 GitHub Release 检查新版本。|Check GitHub Releases for updates.
        检查更新|Check for updates
        检查中…|Checking…
        Google Play 有可用更新。|An update is available on Google Play.
        Google Play 暂无可用更新。|No update is currently available to you on Google Play.
        打开 Google Play|Open Google Play
        Google Play 检查超时，可稍后重试或打开商店。|Google Play timed out. Retry later or open the store.
        无法向 Google Play 检查更新，可打开商店查看。|Unable to check Google Play. You can open the store instead.
        正在检查 Google Play 更新…|Checking Google Play…
        无法打开 Google Play，请稍后重试。|Unable to open Google Play. Try again later.
        无法启动应用内更新，可前往 Google Play 查看。|Unable to start the in-app update. You can open Google Play instead.
        系统安装器报告安装成功。|The system installer reported a successful installation.
        安装已取消或失败。请重新下载并校验后重试；Holon 不会卸载现有应用。|Installation was canceled or failed. Download and verify the update again before retrying. Holon will not uninstall the existing app.
        更新因应用离开前台而中断，请重新下载并校验。|The update was interrupted when the app left the foreground. Download and verify it again.
        无法下载或校验安装包。|Unable to download or verify the installation package.
        无法打开系统安装器。|Unable to open the system installer.
        下载并校验此更新？Android 会在安装前再次询问。|Download and verify this update? Android will ask again before installation.
        下载大小：|Download size:
        正在下载或校验更新…|Downloading or verifying the update…
        安装包已校验，是否继续打开 Android 系统安装器？|The installation package has been verified. Open the Android system installer?
        Android 需要允许 Holon 安装更新。仅在同意后打开设置；返回后仍需再次确认安装。|Android needs permission for Holon to install updates. Settings will open only with your consent. You must confirm installation again after returning.
        请在 Android 系统安装器中完成安装。|Complete installation in the Android system installer.
        可自行选择在浏览器中打开发布页面；Holon 不会下载未经校验的安装包。|You can choose to open the release page in your browser. Holon will not download an installation package without verification.
        下载安装包|Download installation package
        安装更新|Install update
        Android 无法打开安装设置。|Android could not open installation settings.
        打开安装设置|Open installation settings
        重新下载|Download again
        没有浏览器可打开发布页面。|No browser is available to open the release page.
        在浏览器中打开发布页面|Open release page in browser
        用户消息|Operator message
        任务结果|Task result
        外部消息|External message
        定时检查|Scheduled check
        后台续接|Background continuation
        系统唤醒|System wake
        运行时操作|Runtime action
        未知来源|Unknown source
        查看来源|Inspect source
        耗时|Duration
        已展开|Expanded
        已折叠|Collapsed
        收起执行详情|Collapse execution details
        展开执行详情|Expand execution details
        等待结果|Waiting for result
        结果缺失|Result missing
        部分输入未载入|Some inputs are not loaded
        返回会话|Back to conversation
        来源详情|Source details
        消息正文|Message body
        没有文本正文|No text body
        来源与身份|Source and identity
        隐藏结构化信息|Hide structured information
        查看结构化信息|Show structured information
        预览（非完整来源）|Preview (not the complete source)
        登录已失效，请重新登录后查看来源|Sign in again to inspect this source
        没有权限读取这条来源消息|You do not have permission to read this source message
        来源消息不存在或已不可读取|The source message is missing or no longer readable
        当前离线，无法读取完整来源|Offline. The complete source cannot be loaded
        来源暂不可用，请重试|The source is unavailable. Try again
        在系统浏览器打开|Open in system browser
        不会传递 Holon 登录身份，可能需要另行登录。|Your Holon session will not be shared. You may need to sign in separately.
        复制链接|Copy link
        系统打开|Open externally
        重新验证|Revalidate session
        关闭|Close
        连接身份已改变，请在原连接中重新打开链接。|The connection identity changed. Reopen the link in the original connection.
        无法安全打开此链接。|This link cannot be opened safely.
        没有可打开此链接的系统浏览器。|No system browser is available to open this link.
        当前 Android System WebView 不支持安全的身份隔离与清理，请升级 WebView，或在系统浏览器另行登录。|Android System WebView does not support isolated sessions and data cleanup. Update WebView, or sign in separately in your system browser.
        请先恢复当前连接的登录身份，再重新打开网页。|Restore this connection's session before reopening the page.
        无法建立安全的网页会话，请重新验证登录；若仍失败，请重启应用后重试。|Could not create a secure web session. Revalidate your sign-in, or restart the app and try again.
        页面未加载；登录身份不会交给不支持隔离的浏览器。|Page not loaded. Your session will not be shared with a browser that lacks isolation support.
        此版本暂不支持网页下载，请在系统浏览器另行登录后下载。|Web downloads are not supported yet. Sign in separately in your system browser to download.
        无法绑定网页登录身份，请重新验证。|Could not bind the web session. Revalidate your sign-in.
        页面加载失败，请检查连接后重试。|Page failed to load. Check the connection and try again.
        登录已失效，请重新登录。|Your session expired. Sign in again.
        没有权限访问此页面（403）。|Access to this page is forbidden (403).
        页面不存在（404）。|Page not found (404).
        TLS 证书验证失败，已停止加载。|TLS certificate validation failed. Loading stopped.
        为避免重复提交，已阻止表单自动重发。|Automatic form resubmission was blocked to avoid duplicate actions.
        已阻止不安全的网页导航。|Unsafe web navigation was blocked.
        无法安全打开新窗口。|The new window could not be opened safely.
        后台消息|Background messages
        点击消息查看详情|Tap a message for details
        暂无消息预览|No message preview
        消息详情|Message details
        排队中|Queued
        已展开|Expanded
        已折叠|Collapsed
        展开消息|Expand messages
        收起消息|Collapse messages
        复制结果|Copy result
        显示最近过程，更多内容可全屏查看|Showing recent activity. Open full screen for more.
        扫描连接二维码|Scan connection QR code
        HTTPS 默认安全；HTTP 需要确认。扫码可填写地址，登录仍需 token。|HTTPS is recommended; HTTP requires confirmation. Scan to fill the address, then enter a token to sign in.
        当前网络|Current network
        切换网络|Switch network
        切换 Agent|Switch Agent
        关联工作|Related work item
        此产物暂不支持读取|This artifact cannot be opened in the app yet
        正在加载结果…|Loading result…
        结果尚未加载|Result not loaded yet
        结果加载失败|Could not load result
        离线，结果未缓存|Offline · result not cached
        回到最新|Jump to latest
        全屏查看过程|Open process full screen
        打开文件|Open file
        展开编辑|Expand editor
        收起编辑|Collapse editor
        编辑消息|Edit message
        停止本轮？|Stop this turn?
        已完成的结果会保留，当前执行将被中断。|Completed results will be kept. The current execution will be interrupted.
        文件选项|File options
        完成|Done
        Agent 尚未连接可访问的工作区。|This Agent has no accessible workspace yet.
        Agent 的工作计划和验收结果会显示在这里。|The Agent's work plans and results will appear here.
        Assistant 文本|Assistant text
        补充输入|Additional input
        安全存储暂时不可用，请重试|Secure storage is temporarily unavailable. Try again.
        daemon 不支持安全的原生浏览器登录，请升级 daemon|This daemon does not support secure native browser sign-in. Update the daemon.
        HTTP 本身不加密；请只在可信局域网或 Tailscale 等加密隧道中使用|HTTP is not encrypted. Use it only on a trusted LAN or encrypted tunnel such as Tailscale.
        HTTPS 默认安全；HTTP 需要逐次确认。浏览器登录和扫码配对将在后续版本提供。|HTTPS is recommended. HTTP requires confirmation for each login. Browser login and QR pairing are coming later.
        Holon 地址|Holon address
        ‹ 会话|‹ Conversation
        ‹ 本轮|‹ Turn
        ‹ 返回文件列表|‹ Back to files
        ‹ 返回消息|‹ Back to message
        上次同步|Last synced
        下载|Download
        不包含地址、用户、session、token 或会话正文。|Excludes the address, user, session, token and conversation content.
        不支持的产物 locator|Unsupported artifact locator
        产物|Artifacts
        产物与关联工作|Artifacts and related work
        仅显示前 20,000 个字符；保存文件可查看完整内容|Showing only the first 20,000 characters. Save the file to see all content.
        从相册选择|Choose from photos
        代码|Code
        代码已复制|Code copied
        代码高亮|Syntax highlighting
        你的要求|Your request
        例如 https://holon.example.com 或 http://100.64.0.1:7878|For example, https://holon.example.com or http://100.64.0.1:7878
        保存|Save
        保存到设备|Save to device
        停止本轮|Stop turn
        全文可滚动查看|Scroll to read the full text
        全部|All
        关于|About
        关联工作|Related work
        关闭|Close
        常用模型|Common models
        全部模型|All models
        模型|Model
        选择模型|Select model
        当前生效：|Active: 
        Agent 自定义|Agent override
        Auto · 运行时默认|Auto · Runtime default
        Auto · 恢复运行时默认|Auto · Reset to runtime default
        刷新模型|Refresh models
        Harness 默认|Harness default
        下一轮生效：|Next turn: 
        切换失败：|Switch failed: 
        刷新 ACP 选项|Refresh ACP options
        搜索模型|Search models
        暂无模型目录，请刷新后重试|No model catalog yet. Refresh and try again.
        暂无可用模型，请配置凭证后刷新|No usable models. Configure credentials and refresh.
        返回模型列表|Back to model list
        选择思考级别|Reasoning effort
        应用到此 Agent|Apply to this Agent
        待应用：|Pending: 
        当前不可用|Currently unavailable
        默认|Default
        模型更改保存到此 Agent；运行中的任务不会被切换。|Model changes are saved to this Agent. Running tasks are not switched.
        模型已更新|Model updated
        已恢复 Auto 模型|Restored the Auto model
        仅显示常用|Show common models
        查看全部|Show all
        进行中的任务|Active tasks
        暂无进行中的任务|No active tasks
        任务详情|Task details
        刷新任务|Refresh tasks
        查看原回复|View original reply
        收到任务结果|Task result received
        收到 Agent 回复|Agent reply received
        查看任务输出|View task output
        刷新任务输出|Refresh task output
        任务输出为截断预览|Task output is a truncated preview
        暂无任务输出|No task output yet
        正在取消|Cancelling
        已中断|Interrupted
        状态未知|Unknown status
        子 Agent|Child Agent
        文件筛选与排序|File filters and sorting
        按名称排序|Sort by name
        按修改时间排序|Sort by modified time
        关闭图片预览|Close image preview
        关闭搜索|Close search
        关闭预览|Close preview
        再按一次返回桌面|Press Back again to exit
        再次检查|Check again
        分享|Share
        分享或打开|Share or open
        分享结果|Share result
        分享脱敏诊断信息|Share redacted diagnostics
        分享连接诊断|Share connection diagnostics
        分享 Trace|Share trace
        发送 Trace 给 Agent|Send trace to Agent
        分享到 Holon Agent|Share to Holon Agent
        分享内容|Shared content
        暂无可用 Agent，请检查连接后重试。|No Agents available. Check your connection and try again.
        请分析附件中的 Android Trace。|Please analyze the attached Android trace.
        此 Trace 属于其他连接，请重新导出|This trace belongs to another connection. Export it again.
        原 Agent 已不可用，请重新选择。|The original Agent is unavailable. Choose another Agent.
        更换 Agent|Change Agent
        搜索 Agent|Search Agents
        确认后将作为新消息发送；现有草稿不受影响。|A new message will be sent after confirmation. Your draft will stay intact.
        登录后可选择 Agent 完成分享。|Sign in to choose an Agent and finish sharing.
        分享已加入发送队列|Share added to the outbox
        刚刚|Just now
        刷新|Refresh
        导出并分享 Trace|Export and share trace
        条|events
        加载更多工作记录|Load more work items
        加载更早记录|Load earlier history
        加载更早过程|Load earlier activity
        当前与较早过程之间可能还有未加载的记录。|Some activity between the newest and earlier records may not be loaded yet.
        协议|Protocol
        协议：holon-control/1|Protocol: holon-control/1
        原始记录|Raw record
        发送|Send
        发送中|Sending
        发送失败|Failed to send
        取消|Cancel
        受保护的工作区产物，可通过当前 session 读取|Protected workspace artifact, readable with the current session
        受阻|Blocked
        可继续|Ready to continue
        名称|Name
        图片|Image
        图片无法预览，可保存或分享后打开|Cannot preview this image. Save or share it to open elsewhere.
        地址|Address
        添加网络|Add network
        删除网络|Delete network
        删除此网络？|Delete this network?
        此网络的本机配置、登录凭据、缓存、草稿、待发送消息和附件及诊断记录会被清除。远端主机和已发送的工作不受影响。|This network’s saved settings, sign-in credentials, caches, drafts, unsent messages and attachments, and diagnostic logs will be removed from this device. The remote host and work already sent are not affected.
        这是当前网络。删除后将断开连接并返回登录页，不会自动连接其他网络。|This is the current network. Deleting it will disconnect and return to sign-in without connecting to another network automatically.
        正在删除网络…|Deleting network…
        网络已删除|Network deleted
        添加并切换|Add and switch
        当前网络|Current network
        已保存的网络|Saved networks
        连接另一台 Holon 主机|Connect another Holon host
        连接成功后切换到新网络，原网络会保留在此设备上。|After connecting, switch to the new network. The current one stays on this device.
        网络|Networks
        返回设置|Back to Settings
        正在连接|Connecting
        复制代码|Copy code
        失败|Failed
        完整计划|Full plan
        实时更新|Live updates
        尚无活动|No activity yet
        展开  ›|Expand  ›
        工作|Work
        工作中|In progress
        工作记录|Work items
        工作详情|Work item details
        工具调用|Tool calls
        模型请求|Model request
        模型已切换|Model switched
        模型未知|Unknown model
        正在请求|In progress
        成功|Succeeded
        已取消|Canceled
        未记录结束状态|No completion recorded
        状态未知|Status unavailable
        请求超时|Timeout
        连接问题|Connection issue
        凭据正在刷新|Credential refresh in progress
        请求频率受限|Rate limited
        额度或付款限制|Quota or payment limit
        服务提供方错误|Provider error
        提供方返回空响应|Empty provider response
        身份验证问题|Authentication issue
        接口契约不匹配|API contract mismatch
        提供方响应无效|Invalid provider response
        不支持的传输方式|Unsupported transport
        服务提供方不可用|Provider unavailable
        毫秒|ms
        秒|s
        已完成|Completed
        已排队|Queued
        已接收|Received
        已提交输入|Input submitted
        已连接|Connected
        已同步|Synced
        加载中|Loading
        未加载|Not loaded
        更新中|Updating
        上次同步内容 · 更新中|Last synced content · Updating
        正在加载 Agent…|Loading Agents…
        正在连接并获取此网络的 Agent 列表。|Connecting and loading this network's Agents.
        暂时无法加载 Agent|Agents unavailable
        没有可用缓存，请连接网络后重试。|No cached Agents; connect to the network and retry.
        当前离线，暂无本地缓存|Offline; no cached Agents available
        开始会话|Start a conversation
        当前工作|Current work
        当前步骤|Current step
        当前筛选没有工作记录|No work items match this filter
        当前身份|Current identity
        当前连接|Current connection
        待发送|Pending
        待运行|Runnable
        我确认此地址位于可信网络或加密隧道中|I confirm this address is on a trusted network or encrypted tunnel
        打开|Open
        打开完整计划|Open full plan
        打开查看工具输入与输出|Open tool input and output
        执行中|Running
        执行记录|Activity
        命令|Command
        技术详情|Technical details
        拍照|Take photo
        排版|Rendered
        搜索|Search
        搜索名称或 ID|Search name or ID
        查看更多子 Agent|Show more subagents
        加载失败，点击重试|Could not load. Tap to retry
        已展开|Expanded
        已折叠|Collapsed
        摘要|Summary
        标准输出|Standard output
        错误输出|Standard error
        错误|Error
        退出状态|Exit status
        记录|Record
        收起  ⌃|Collapse  ⌃
        收起原始记录|Hide raw record
        收起技术详情|Hide technical details
        收起步骤记录|Hide steps
        收起计划预览|Hide plan preview
        收起连接诊断|Hide connection diagnostics
        文件|Files
        文件为空|File is empty
        文件列表|File list
        文件较大，使用源码模式连续阅读|Large file: using source mode for continuous reading
        文件较大，已关闭高亮以保持滚动流畅|Large file: syntax highlighting disabled for smooth scrolling
        新结果|New result
        无法读取文本预览，请重新读取或保存后打开|Cannot read the text preview. Try again or save the file to open it.
        旧版会话无法完整关联到本轮|Older conversation activity cannot be fully linked to this turn
        显示|Show
        暂无新的工作摘要|No new work summary
        更新|Updated
        更早记录暂不可读取|Earlier history is unavailable
        更早过程暂不可读取|Earlier activity is unavailable
        最新|Newest
        最近产物|Recent artifacts
        有进行中的 WorkItem|Active work item
        本机移除|Remove locally
        本机缓存、草稿和待发送附件会被清除。已发送给主机的工作不会撤回。|Local cache, drafts and pending attachments will be cleared. Work already sent to the host will not be recalled.
        本轮仅保留了部分执行过程|Only part of this turn's activity is retained
        本轮失败|Turn failed
        本轮执行过程不可用|Turn activity unavailable
        本轮未完成|Turn incomplete
        本轮过程|Turn activity
        查找当前文件夹|Filter this folder
        查看 Agent 结果|View Agent results
        查看|View
        查看关联 brief|View related brief
        查看原始记录|View raw record
        查看工作详情|View work item
        查看计划预览|Preview plan
        查看过程  ›|View activity  ›
        查看连接诊断|View connection diagnostics
        正在准备附件…|Preparing attachments…
        正在恢复 Holon…|Restoring Holon…
        正在登录|Signing in
        正在等你回应|Waiting for your reply
        正在读取|Loading
        正在读取…|Loading…
        正在读取图片…|Loading image…
        正在读取文本预览…|Loading text preview…
        正在读取计划…|Loading plan…
        此 Holon 版本未提供计划文件的读取位置|This Holon version does not expose the plan file location
        此产物没有可读取 locator|This artifact has no readable locator
        此处只显示计划开头|Only the beginning of the plan is shown here
        步骤记录|Steps
        没有匹配的 Agent|No matching Agents
        没有匹配的文件|No matching files
        没有可浏览的 workspace|No browsable workspaces
        没有可读取的工具输入或输出。|No readable tool input or output.
        没有摘要|No summary
        没有目标说明|No objective provided
        没有结果摘要|No result summary
        消息|Messages
        添加附件|Add attachment
        清除|Clear
        版本|Version
        状态|Status
        用户|User
        登录|Sign in
        登录后只保存可撤销的会话，不保存原始令牌|Only a revocable session is saved after sign-in; the original token is not stored
        目前没有工作中的 Agent|No Agents in progress
        目前没有未读结果|No unread results
        目前没有需要回应的 Agent|No Agents need a reply
        待处理|Pending
        目标|Objective
        目标、进度、结果与关联产物将在这里打开。|Objectives, progress, results and related artifacts will appear here.
        相关工作|Related work
        离线缓存|Offline cache
        网络波动，正在自动重试|Network hiccup; retrying automatically
        网络暂时不可用，已保留当前内容；恢复后可重试|Network unavailable; current content is kept and you can retry after recovery
        连接异常|Connection issue
        空闲|Idle
        等任务结果|Waiting for task results
        等你回应|Waiting for your reply
        等外部变化|Waiting for external changes
        等待下一次调度|Waiting for the next run
        等待中|Waiting
        等待更多信息|Waiting for more information
        结果|Results
        结果、工作和文件将在这里打开。|Results, work items and files will open here.
        结果暂不可用|Result unavailable
        结果未知 · 将安全重试|Outcome unknown · will retry safely
        结果没有文本说明|Result has no text description
        结果载入中|Loading result
        给 Agent 发送消息…|Message the Agent…
        继续你正在进行的工作|Continue your work
        编辑|Edit
        能力|Capabilities
        自动换行|Wrap lines
        触发输入|Trigger input
        计划|Plan
        计划文件可用，但没有内联预览。|Plan file available, but there is no inline preview.
        计划预览|Plan preview
        认证|Authentication
        设置|Settings
        原始访问令牌不落盘；可撤销的会话凭据在设备上加密保存。|The original access token is not written to disk; revocable session credentials are stored encrypted on this device.
        隐私政策|Privacy policy
        访问令牌（token）|Access token
        调整搜索或显示隐藏文件。|Change the filter or hidden-file setting.
        调整搜索词或筛选条件后再试。|Change your search or filters and try again.
        较早的执行活动已超出保留窗口|Earlier activity is outside the retention window
        输入|Input
        输出|Output
        返回|Back
        返回上一级|Back
        返回上一级继续浏览。|Go to the parent folder to continue browsing.
        返回工作列表|Back to work items
        返回结果|Back to results
        还没有 Agent|No Agents yet
        还没有工作记录|No work items yet
        这一段无法读取|Could not read this section
        这个文件夹是空的|This folder is empty
        这个筛选暂无 Agent|No Agents in this filter
        这项工作没有独立的结果摘要。|This work item has no separate result summary.
        这项工作的详情可直接打开，不依赖工作列表是否已加载。|Open this work item directly, even if the work list has not loaded.
        进度|Progress
        进行中|In progress
        连接 Holon|Connect to Holon
        连接已有 Holon 主机的移动工作台。打开应用后同步最新状态。|A mobile workspace for your Holon host. Opening the app syncs the latest state.
        连接成功后，Agent 会显示在这里。|Agents will appear here after you connect.
        连接诊断|Connection diagnostics
        退出并清除本机数据|Sign out and clear local data
        退出并清除本机数据？|Sign out and clear local data?
        退出登录|Sign out
        选择“全部”查看其他 Agent。|Select All to view other Agents.
        选择“全部”查看其他工作。|Select All to view other work items.
        选择“全部”查看所有 Agent。|Select All to view every Agent.
        选择一个 Agent|Select an Agent
        选择一个 WorkItem|Select a work item
        选择文件|Choose file
        部分执行活动暂不支持展示|Some activity cannot be displayed yet
        部分执行活动缺少本轮关联|Some activity is not linked to this turn
        重新登录|Sign in again
        重新登录当前主机|Sign in to this host again
        重新登录当前主机？|Sign in to this host again?
        重试|Retry
        链接|Link
        附件|Attachment
        隐藏|Hide
        隐藏文件|Hidden files
        需回应|Needs reply
        需注意|Needs attention
        需要一台已运行的 Holon 主机，以及该主机提供的访问令牌。|You need a running Holon host and its access token.
        需要处理|Needs attention
        预览|Preview
        预览产物|Preview artifact
        预览已截断|Preview truncated
        （空消息）|(Empty message)
        应用语言|App language
        系统默认|System default
        语言|Language
        HTTP 本身不加密，请确认仅在可信网络或加密隧道中使用|HTTP is not encrypted. Confirm that you are using a trusted network or encrypted tunnel.
        Holon 主机或登录身份已改变，请重新登录|The Holon host or signed-in identity changed. Sign in again.
        TLS 连接失败，请检查证书和 HTTPS 配置|TLS connection failed. Check the certificate and HTTPS configuration.
        daemon 不支持此功能，请检查版本|The daemon does not support this feature. Check its version.
        daemon 响应不兼容|Incompatible daemon response
        daemon 拒绝了兼容性握手|The daemon rejected the compatibility handshake
        daemon 未报告消息大小限制，请升级 daemon|The daemon did not report a message size limit. Upgrade the daemon.
        daemon 未报告附件大小限制，请升级 daemon|The daemon did not report attachment size limits. Upgrade the daemon.
        当前离线，消息已保存，恢复连接后自动重试|Offline; message saved and will retry automatically after reconnecting.
        会话暂时离线，显示缓存|Conversation offline; showing cached content
        会话实时同步恢复中；发送不受影响，回复将通过快照刷新|Restoring live conversation sync; messages can still be submitted and replies will refresh through snapshots
        正在通过会话快照同步，实时连接恢复后自动切换|Syncing conversation snapshots; live updates will resume automatically
        会话实时同步不可用，正在刷新会话快照|Live conversation sync unavailable; refreshing conversation snapshots
        会话记录已重置，请刷新后重试|Conversation history was reset. Refresh and try again.
        只有未发送成功的消息可以移除|Only messages that failed to send can be removed
        只有未发送成功的消息可以编辑|Only messages that failed to send can be edited
        地址必须使用 HTTP 或 HTTPS|The address must use HTTP or HTTPS
        地址必须是完整的 Holon HTTP(S) 地址|Enter a complete Holon HTTP(S) address
        地址格式无效|Invalid address format
        地址路径只能为空或 /api|The address path must be empty or /api
        已从本机移除未发送消息|Unsent message removed from this device
        已打开文件；段落定位暂不可用|File opened; jumping to a section is not available yet
        已移回输入框；修改后发送会使用新的请求 ID|Moved back to the composer. Sending the edited message will use a new request ID.
        当前离线，显示上次同步内容|Offline; showing last synced content
        待发送附件已不存在，请重新选择文件|Pending attachment is missing. Choose the file again.
        执行记录已重置，请重新打开本轮过程|Activity was reset. Reopen this turn's activity.
        找不到 Holon 主机，请检查地址|Holon host not found. Check the address.
        无法写入所选位置|Cannot write to the selected location
        无法读取所选文件|Cannot read the selected file
        无法连接 Holon 主机，请确认 daemon 已启动|Cannot reach the Holon host. Make sure the daemon is running.
        无法连接 Holon，请检查网络和地址|Cannot connect to Holon. Check the network and address.
        服务端没有提供计划文件位置|The server did not provide the plan file location
        服务端没有提供计划的工作区标识|The server did not provide a workspace ID for the plan
        正在停止本轮…|Stopping turn…
        正在安全登录…|Signing in securely…
        消息不属于当前登录身份|This message belongs to a different signed-in identity
        配对码无效或已过期，请在 macOS 菜单重新生成|Pairing code is invalid or expired. Generate a new one in the macOS menu.
        登录已失效，请重新登录|Session expired. Sign in again.
        计划不属于当前 Agent|This plan belongs to a different Agent
        请求标识冲突，请重新发送|Request ID conflict. Send again.
        请输入 Holon 地址|Enter the Holon address
        请输入 token|Enter the token
        下一步|Next
        服务器拒绝了登录方式查询，请检查服务器配置|The server refused sign-in method discovery. Check the server configuration.
        服务器登录方式不受支持，请检查 Holon 版本和服务器配置|The server's sign-in method is unsupported. Check the Holon version and server configuration.
        更改地址|Change address
        正在检查|Checking
        正在检查服务器登录方式…|Checking the server's sign-in method…
        输入你自己的 Holon 主机地址，或扫描主机提供的连接二维码。|Enter your own Holon host address, or scan its connection QR code.
        此服务器使用组织登录，请在浏览器中完成认证后返回 Holon。|This server uses organization sign-in. Complete authentication in your browser, then return to Holon.
        无法打开浏览器，请确认已安装浏览器后重试|Unable to open a browser. Install a browser and try again.
        HTTPS 默认安全；HTTP 需要确认。登录方式由你的 Holon 主机决定。|HTTPS is secure by default; HTTP requires confirmation. Your Holon host determines the sign-in method.
        输入无效|Invalid input
        输入框已有内容，请先发送或清空，再编辑失败消息|The composer is not empty. Send or clear it before editing a failed message.
        连接中断，正在重连；当前显示上次同步的内容|Connection lost; reconnecting. Showing last synced content.
        附件或请求过大|Attachment or request is too large
        预览文件已不存在，请重新读取后再保存|The preview file is missing. Reload it before saving.
        文件已不可用|File is unavailable
        未知|Unknown
        举报|Report
        消息操作|Message actions
        举报这条内容|Report this content
        选择最符合的原因，可附加说明。举报会提交到运行时的内容审核流程。|Pick the closest reason and add optional detail. It is sent to the runtime content-review flow.
        有害或辱骂内容|Harmful or abusive
        色情或性内容|Sexual content
        仇恨或骚扰|Hate or harassment
        自残或自杀|Self-harm or suicide
        暴力内容|Violence
        隐私泄露|Privacy leak
        垃圾信息或其他|Spam or other
        补充说明（可选）|Additional details (optional)
        提交举报|Submit report
        举报已提交，感谢反馈|Report submitted. Thank you.
        请选择举报原因|Choose a reason for the report
        举报信息无效，请重新选择原因后提交|The report was rejected. Choose a reason and try again.
        这条内容已不可举报，可能已被移除|This content can no longer be reported. It may have been removed.
        举报过于频繁，请稍后再试|Too many reports. Try again later.
        """.trimIndent().lineSequence().filter { it.isNotBlank() }.associate { line ->
            val separator = line.indexOf('|')
            check(separator > 0) { "Invalid UI translation: $line" }
            line.substring(0, separator) to line.substring(separator + 1)
        }

    private fun dynamicEnglish(source: String): String? {
        fun match(pattern: String) = Regex(pattern).matchEntire(source)?.groupValues
        fun count(value: String, singular: String, plural: String = "${singular}s") =
            "$value ${if (value == "1") singular else plural}"

        match("页面返回错误（(\\d+)），可手动重试。")?.let { return "Page returned an error (${it[1]}). Retry manually." }
        match("(\\d+|—) 个 Agent")?.let { return count(it[1], "Agent") }
        match("(\\d+) 个子 Agent")?.let { return count(it[1], "subagent") }
        match("(\\d+) 个待回复")?.let { return "${it[1]} awaiting reply" }
        match("(\\d+) 个需关注")?.let { return "${it[1]} need attention" }
        match("(\\d+) 个运行中")?.let { return "${it[1]} running" }
        match("(\\d+) 个 Agent · (已同步|已连接|离线缓存|连接异常)(.*)")?.let { (_, value, status, clock) ->
            return "${count(value, "Agent")} · ${translate(status, "en")}$clock"
        }
        match("(\\d+) 条输入正在排队")?.let { return "${count(it[1], "input")} queued" }
        match("(\\d+) 条新活动")?.let { return "${count(it[1], "new activity", "new activities")}" }
        match("(\\d+) 个未读结果")?.let { return count(it[1], "unread result") }
        match("产生 (\\d+) 个产物")?.let { return "Produced ${count(it[1], "artifact")}" }
        match("已加载 (\\d+) 项 · (\\d+) 项进行中 · (\\d+) 项已完成")?.let {
            return "${it[1]} loaded · ${it[2]} in progress · ${it[3]} completed"
        }
        match("(\\d+)/(\\d+) 步")?.let { return "${it[1]}/${it[2]} steps" }
        match("查看步骤记录 · (\\d+)/(\\d+)")?.let { return "View steps · ${it[1]}/${it[2]}" }
        match("(\\d+) 分钟前")?.let { return "${count(it[1], "minute")} ago" }
        match("(\\d+) 小时前")?.let { return "${count(it[1], "hour")} ago" }
        match("(\\d+) 天前")?.let { return "${count(it[1], "day")} ago" }
        match("(\\d+) 周前")?.let { return "${count(it[1], "week")} ago" }
        match("附件限制：图片 (\\d+) B，文件 (\\d+) B")?.let { return "Attachment limits: image ${it[1]} B, file ${it[2]} B" }
        match("([^，]+)，点按放大")?.let { return "${it[1]}, tap to enlarge" }
        match("(.+) 不支持内置预览，可下载或分享后打开")?.let { return "No built-in preview for ${it[1]}. Download or share to open it." }
        match("(图片|文件)不能超过 (.+)")?.let { return "${translate(it[1], "en")} must not exceed ${it[2].replace(" 字节", " bytes")}" }
        match("消息和附件编码后不能超过 (.+)")?.let { return "The encoded message and attachments must not exceed ${it[1]}" }
        match("服务端错误（HTTP (\\d+)）")?.let { return "Server error (HTTP ${it[1]})" }
        match("协议不兼容：daemon (.+)，请升级 App 或 daemon")?.let { return "Incompatible protocol: daemon ${it[1]}. Upgrade the app or daemon." }
        match("(.+)（下一轮：(.+)）")?.let { return "${it[1]} (next: ${it[2]})" }
        match("(.+)（切换失败：(.+)）")?.let { return "${it[1]} (switch failed: ${it[2]})" }
        match("(.+)（待生效）")?.let { return "${it[1]} (pending)" }

        val prefixes = listOf(
            "‹ 返回" to "‹ Back to ",
            "网页图片 · " to "Web image · ",
            "图片 · " to "Image · ",
            "状态：" to "Status: ",
            "认证方式：" to "Authentication: ",
            "能力：" to "Capabilities: ",
            "向 " to "Tell ",
            "过程可能不完整 · " to "Activity may be incomplete · ",
            "当前 · " to "Current · ",
            "移除 " to "Remove ",
            "分享 " to "Share ",
            "正在保存 " to "Saving ",
            "已保存到设备：" to "Saved to device: ",
            "无法保存已读状态：" to "Could not save read state: ",
            "无法加载未读数：" to "Could not load unread counts: ",
            "列表同步已暂停：" to "List sync paused: ",
            "无法打开计划：" to "Could not open plan: ",
            "文件无法打开：" to "Could not open file: ",
            "不支持的文件类型：" to "Unsupported file type: ",
            "不支持的附件类型：" to "Unsupported attachment type: ",
            "待发送附件已不存在：" to "Pending attachment is missing: ",
            "daemon 缺少能力：" to "Daemon is missing capabilities: ",
            "无法读取文件：" to "Could not read file: ",
            "无法读取 Markdown：" to "Could not read Markdown: ",
        )
        prefixes.firstOrNull { source.startsWith(it.first) }?.let { (zh, en) ->
            val suffix = source.removePrefix(zh)
            if (zh == "向 " && suffix.endsWith(" 说明你希望完成的工作。")) {
                return "Tell ${suffix.removeSuffix(" 说明你希望完成的工作。")} what you want to get done."
            }
            val userSuppliedSuffixes = setOf("‹ 返回", "网页图片 · ", "图片 · ", "当前 · ", "移除 ", "分享 ", "正在保存 ")
            return en + if (zh in userSuppliedSuffixes) suffix else translate(suffix, "en")
        }
        if (source.startsWith("保存失败：") && source.endsWith("。所选位置可能留下不完整文件。")) {
            return "Save failed: ${translate(source.removePrefix("保存失败：").removeSuffix("。所选位置可能留下不完整文件。"), "en")}. The selected location may contain an incomplete file."
        }
        return null
    }
}

internal fun ui(source: String): String = UiCopy.text(source)
