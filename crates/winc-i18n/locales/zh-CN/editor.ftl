## 编辑区的占位页和欢迎页。

editor-preview-failed = 无法显示预览：{ $reason }
editor-show-source = 显示源代码
editor-no-comment = { $language } 没有注释写法
editor-reading = 正在读取「{ $name }」…
editor-reading-progress = 正在读取「{ $name }」… { $percent }%
editor-reading-prefix = 文件开头 · 只读预览 · 正在读取 { $percent }%
editor-reading-prefix-editable = 文件开头可编辑 · 全文读完后可保存 · 正在读取 { $percent }%
editor-reading-draft-recovered = 无法将文件开头的修改合入全文，已在未命名标签中保留草稿。
editor-reading-draft-limit = 请等文件索引完成后再执行此操作。
editor-reading-failed = 无法读取「{ $name }」
editor-open-in-browser = 在浏览器中查看
editor-open-anyway = 以文本打开
editor-retry = 重试
editor-page-starting = 正在启动「{ $name }」…
editor-page-control-play = 播放
editor-page-control-pause = 暂停
editor-page-control-repeat = 重复播放
editor-page-play = 播放动画
editor-page-pause = 暂停动画
editor-page-previous-frame = 上一帧
editor-page-next-frame = 下一帧
editor-page-restart = 重新启动
editor-page-show-log = 查看输出
editor-page-gone = 此页面所属的插件已不可用。
editor-welcome-open = 打开文件或目录
editor-welcome-open-file = 打开文件
editor-welcome-open-folder = 打开目录
editor-welcome-new-file = 新建文件
editor-welcome-go-to-file = 转到文件
editor-welcome-find-in-files = 在文件中查找
editor-welcome-toggle-sidebar = 显示或隐藏侧栏
editor-welcome-settings = 设置
editor-line-truncated = … 此行过长，仅显示前 { $count } 个字符
editor-line-show-whole = 显示整行
editor-blame-uncommitted = 未提交

## 查找、替换和多光标。

editor-no-other-match = 无其他匹配项
editor-no-match = 无匹配项
editor-too-many-matches = 匹配项过多，仅选中前 { $count } 处
editor-too-many-cursors = 光标过多，仅保留 { $count } 个
editor-replace-none = 无可替换的匹配项
editor-replaced = 已替换 { $count } 处
editor-find-large-multiline = 大文件不支持正则跨行查找
editor-replace-all-pending = 查找尚未完成，请稍后再全部替换
editor-replace-all-too-many = 匹配超过 1000000 处，无法全部替换
editor-replace-all-gave-up = 正则表达式在部分行上回溯过多，查找结果不完整，无法全部替换
editor-replace-all-incomplete = 匹配范围不完整，未执行替换，请重新查找
editor-replace-all-changed = 文档或查找替换条件已更改，未执行替换
editor-replace-all-running = 正在准备全部替换，关闭查找条可取消
editor-replace-all-cancelled = 已取消全部替换
editor-replace-all-confirm-size = 本次替换将累计写入约 { $size } 的新文字，继续吗？
editor-replace-all-confirm-required = 大批量写入需要确认。保留原文和撤销记录还会占用额外内存，内存不足时请取消并缩小范围。
editor-replace-too-long = 匹配的文本过长，无法替换
editor-large-no-multi-cursor = 文件过大，不支持多光标查找

## 换行与折叠。

editor-word-wrap-on-large = 文件过大，无法自动换行
editor-word-wrap-on-pending = 已开启自动换行（大文件模式）
editor-word-wrap-on-table = 按列对齐的表格不支持自动换行，关闭「CSV、TSV 按列对齐」后可换行
editor-word-wrap-on = 已开启自动换行
editor-word-wrap-off = 已关闭自动换行
editor-fold-large = 文件过大，无法折叠
editor-bracket-guides-large = 文件过大，无法显示括号对引导线
editor-large-whole-file = 文件过大，无法对整个文件执行此操作

## 书签、符号、定义和用法。

editor-bookmark-added = 已添加书签
editor-bookmark-removed = 已移除书签
editor-bookmark-none = 此文件中暂无书签
editor-bookmark-none-workspace = 此工作区中暂无书签
editor-bookmark-filter = 搜索书签路径或内容
editor-bookmark-no-match = 无匹配的书签
editor-bookmark-clear-all = 全部清除
editor-bookmark-clear-confirm = 清除全部书签？
editor-bookmark-clear-detail = 将清除列表中的全部 { $count } 个书签，包括筛选后隐藏的书签。
editor-bookmark-cleared = 已清除 { $count } 个书签
editor-no-open-file = 未打开文件
editor-symbol-function = 函数
editor-symbol-method = 方法
editor-symbol-type = 类型
editor-symbol-module = 模块
editor-symbol-variable = 变量
editor-symbol-heading = 标题
editor-symbol-section = 小节
editor-definition-no-name = 光标处无可查找的名称
editor-no-link = 光标处无链接
editor-call-hierarchy = 调用层级
editor-call-incoming = 调用者
editor-call-outgoing = 被调用者
editor-call-loading = 正在加载…
editor-call-none = 光标处没有可调用的符号
editor-call-failed = 无法加载调用层级
editor-call-expired = 已过期，请重新查询
editor-call-retry = 展开重试
editor-call-recursive = 递归调用
editor-call-no-callers = 没有调用者
editor-call-no-callees = 没有被调用者
editor-references-waiting = 正在查找引用… · Esc 取消
editor-references-timeout = 查找引用超时
editor-references-disconnected = 语言服务器连接已断开
editor-references-failed = 查找引用失败
editor-usages-not-found = 未找到「{ $name }」的其他用法
editor-header-source-not-found = 未找到对应的头文件或源文件
editor-related-file-not-found = 此文件夹中没有相关文件
editor-definition-at-caret = 光标处即为「{ $name }」的定义
editor-definition-not-found = 未找到「{ $name }」的定义
editor-implementation-not-found = 未找到「{ $name }」的实现
editor-supertypes-not-found = 未找到「{ $name }」的父级类型
editor-declaration-not-found = 未找到「{ $name }」的声明
editor-type-definition-not-found = 未找到「{ $name }」的类型定义
editor-implementation-unavailable = 语言服务器不支持查找实现
editor-supertypes-unavailable = 语言服务器不支持查找父级类型
editor-declaration-unavailable = 语言服务器不支持查找声明
editor-type-definition-unavailable = 语言服务器不支持查找类型定义
editor-open-folder-first = 请先打开一个目录
editor-places-definitions-count = { $count } 处定义
editor-places-usages-count = { $count } 个用法
editor-places-implementations-count = { $count } 处实现
editor-places-supertypes-count = { $count } 个父级类型
editor-places-declarations-count = { $count } 处声明
editor-places-type-definitions-count = { $count } 处类型定义
editor-places-bookmarks-count = { $count } 个书签
editor-places-location-count = { $count } 处位置
editor-places-search-count = { $count } 个结果
editor-places-no-match = 无匹配的位置
editor-places-usages-suffix = { " " }的用法
editor-places-definitions-suffix = { " " }的定义
editor-places-implementations-suffix = { " " }的实现
editor-places-supertypes-suffix = { " " }的父级类型
editor-places-declarations-suffix = { " " }的声明
editor-places-type-definitions-suffix = { " " }的类型定义
editor-places-definitions = 定义
editor-places-implementations = 实现
editor-places-supertypes = 父级类型
editor-places-declarations = 声明
editor-places-type-definitions = 类型定义
editor-places-usages = 用法
editor-places-bookmarks = 书签
editor-places-jump-history = 跳转历史
editor-jump-history-none = 暂无跳转历史

## 差异视图。

editor-diff-identical = 无差异
editor-diff-unchanged-lines = { $count } 行未更改
editor-diff-empty-file = 空文件

## 编码。

editor-encoding-gb18030 = 简体中文 (GB18030)
editor-encoding-gbk = 简体中文 (GBK)
editor-encoding-big5 = 繁体中文 (Big5)
editor-encoding-shift-jis = 日文 (Shift JIS)
editor-encoding-euc-jp = 日文 (EUC-JP)
editor-encoding-euc-kr = 韩文 (EUC-KR)
editor-encoding-windows-1252 = 西欧 (Windows 1252)
editor-encoding-mac-roman = 西欧 (Mac Roman)
editor-encoding-windows-1250 = 中欧 (Windows 1250)
editor-encoding-windows-1251 = 西里尔文 (Windows 1251)
editor-encoding-koi8-r = 西里尔文 (KOI8-R)
editor-encoding-windows-1253 = 希腊文 (Windows 1253)
editor-encoding-windows-1254 = 土耳其文 (Windows 1254)
editor-encoding-windows-1255 = 希伯来文 (Windows 1255)
editor-encoding-windows-1256 = 阿拉伯文 (Windows 1256)
editor-encoding-windows-1257 = 波罗的海文 (Windows 1257)
editor-encoding-windows-1258 = 越南文 (Windows 1258)
editor-encoding-windows-874 = 泰文 (Windows 874)
editor-encoding-lossy = 非 UTF-8
editor-encoding-binary = 二进制
editor-encoding-unicode-escapes = Unicode 转义 (\uXXXX)
editor-encoding-unicode-escapes-short = Unicode 转义
editor-encoding-unencodable = 「{ $char }」无法以 { $encoding } 编码保存，请使用「通过编码保存」另存为 UTF-8

## 读写文件。

editor-file-no-path = 文件尚无路径
editor-original-changed = 磁盘上的文件在打开后已被其他程序修改
editor-remote-save-unconfirmed = 无法确认「{ $name }」是否已写入远端。已保留本地编辑并暂停自动保存，请先核对远端文件。{ $error }
editor-remote-save-mirror = 「{ $name }」已写入远端，但无法更新本地副本。已保留本地编辑并暂停自动保存，请先核对远端文件。{ $error }
editor-large-identity = 文件有多个硬链接或属于其他用户，保存大文件需替换原文件，会断开链接或改变属主
editor-large-handed-save = 大文件不能以管理员身份保存
editor-remote-path-unavailable = 无法在远端主机上展开 $PATH
editor-moved-while-saving = 文件在保存期间被移走
editor-large-cannot-compare = 文件过大，无法比较
editor-compare-no-text = 当前标签页中没有可比较的文本
editor-compare-no-other-tab = 没有其他可比较的文本标签
editor-compare-invalid-tabs = 请选择两个文本标签进行比较
editor-compare-clipboard-empty = 剪贴板中没有文字
editor-compare-changed = 比较之后文件已有改动，已刷新比较
editor-compare-copy-edited = 复制之后文件又有修改，请在文件的标签页中撤销
editor-compare-clipboard-too-large = 剪贴板中的文字过大，无法比较
editor-compare-clipboard-identical = 「{ $name }」与剪贴板中的文字相同
editor-compare-clipboard-identical-selection = 所选内容与剪贴板中的文字相同
editor-compare-clipboard-title = 剪贴板 ↔ { $name }
editor-compare-saved-untitled = 「{ $name }」尚未保存过
editor-compare-saved-failed = 无法读取「{ $name }」：{ $error }
editor-compare-saved-identical = 「{ $name }」与已保存的版本相同
editor-compare-saved-title = 已保存的版本 ↔ { $name }
editor-compare-side-clipboard = 剪贴板
editor-compare-side-saved = 已保存的版本
editor-compare-side-line = { $name } 第 { $line } 行
editor-compare-side-lines = { $name } 第 { $first }–{ $last } 行
editor-large-no-unicode-escapes = 文件过大，不支持 Unicode 转义
editor-remote-copy-no-cache = 无法确定本机的缓存目录，远端的大文件需要先复制到本机才能打开
editor-file-read-only = 文件为只读
editor-temp-file-failed = 无法创建临时文件
editor-large-original-truncated = 原文件读取失败或已被截短，内容不完整
editor-paste-cannot-copy = 无法复制此项
editor-paste-into-itself = 无法复制到其自身内部
editor-download-skipped-special = 不是普通文件
editor-download-skipped-link-missing = 符号链接的目标不存在
editor-download-skipped-link-folder = 符号链接指向目录
editor-download-skipped-link-loop = 符号链接存在循环
editor-open-binary = 此文件为二进制文件，无法打开
editor-open-too-large = 文件过大（{ $size } MB），超过 { $limit } GB 的上限
editor-unreadable-not-found = 文件不存在
editor-new-file = 新文件，保存后写入磁盘
editor-unreadable-permission = 无读取权限
editor-unreadable-failed = 读取失败（{ $error }）
editor-unsupported-image = 图片
editor-unsupported-workbook = 工作簿
editor-unsupported-sqlite = SQLite 数据库
editor-unsupported-docx = Word 文档
editor-unsupported-pptx = PowerPoint 演示文稿
editor-unsupported-epub = EPUB 电子书
editor-unsupported-pdf = PDF 文档
editor-unsupported-binary = 二进制文件或不支持的文本编码（{ $size }），无法显示预览
editor-unsupported-too-large = 文件大小（{ $size } GiB）超过文本打开上限（{ $limit } GiB），可按需查看字节
editor-unsupported-unreadable = { $reason }，无法显示预览
editor-size-bytes = { $count } 字节

## 外部程序。

editor-process-timeout = 超时
editor-latex-stalled = 编译 { $minutes } 分钟没有任何输出，已经停止
editor-process-too-large = 输出过多
editor-process-cancelled = 已取消
editor-process-no-stdout = 无法获取标准输出

## 只读和不能编辑的原因。

editor-readonly-pending = 文件尚未读取
editor-readonly-unsupported = 文件无法预览，无法编辑
editor-readonly-previewing = 正在预览，切换到源代码后才能编辑
editor-readonly-tab = 此标签页为只读
editor-readonly-all = 所有文件已设为只读
editor-readonly-locked = 文件已设为只读
editor-readonly-binary = 二进制文件，已以只读方式打开
editor-readonly-long-lines = 文件中有超过 16 MB 的行，已以只读方式打开
editor-readonly-not-utf8 = 文件不是 UTF-8 编码，已以只读方式打开
editor-selection-too-large-to-edit = 选区超过 16 MB，无法编辑
editor-vim-unsupported = Vim 模式尚不支持此命令
editor-vim-too-large = 涉及的文本过多，未执行
editor-vim-register-empty = 寄存器 { $name } 为空
editor-vim-register-read-only = 寄存器 { $name } 为只读
editor-vim-not-found = 未找到模式
editor-vim-bad-pattern = 模式的第 { $column } 个字符处有无法识别的写法
editor-vim-no-symbols = 语言服务器尚未给出此文件的函数和类型
editor-vim-no-search = 尚未查找
editor-vim-no-mark = 未设置标记 { $name }
editor-vim-bad-command = 无法识别的命令
editor-vim-bad-argument = 命令的参数有误
editor-vim-bad-range = 范围有误
editor-vim-no-substitute = 尚未替换
editor-vim-no-command = 尚未执行命令行
editor-vim-interrupted = 执行的步数或时间超过上限，已中止
editor-vim-unknown-option = 无法识别的选项 { $name }
editor-vim-substituted = 已替换 { $count } 处
editor-vim-substituted-lines = 已在 { $lines } 行中替换 { $count } 处
editor-vim-matched = { $lines } 行中有 { $count } 处匹配
editor-vim-more-lines = 增加 { $count } 行
editor-vim-fewer-lines = 减少 { $count } 行
editor-vim-no-buffer = 未找到该文档
editor-vim-no-file = 光标处不是已有文件的路径
editor-vim-file-exists = 文件已存在，加 ! 可覆盖
editor-vim-file-unknown = 无法确认远端是否已有该文件，加 ! 写入
editor-vim-written = 已写出 { $name }
editor-vim-diff-read-only = 差异的此侧为只读
editor-vim-help-title = Vim 模式：命令一览
editor-vim-help-modes = 模式：N 普通，V 可视，O 等待动作，I 插入
editor-vim-help-keys = 按键
editor-vim-help-mode = 模式
editor-vim-help-kind = 种类
editor-vim-help-status = 状态
editor-vim-help-motion = 动作
editor-vim-help-operator = 操作符
editor-vim-help-object = 文本对象
editor-vim-help-command = 命令
editor-vim-help-prefix = 前缀
editor-vim-help-supported = 支持
editor-vim-help-unsupported = 不支持
editor-vim-help-ex = 命令行的命令（方括号中的部分可省略）
editor-vim-help-options = :set 的选项（括号中是缩写）
editor-vim-help-lists = 列表与只读视图（文件树、搜索结果、大纲、提交列表、Git 日志、只读的预览）
editor-vim-help-list-move = 上下移动
editor-vim-help-list-ends = 移到第一行、最后一行
editor-vim-help-list-page = 向下、向上翻页
editor-vim-help-list-fold = 收起、展开（仅列表）
editor-vim-help-list-open = 打开（仅列表）
editor-vim-help-list-focus = 在侧栏、编辑区与终端之间移动焦点
editor-vim-help-tree = 文件树
editor-vim-key-notice = { $key } 已由 Vim 处理，未执行「{ $action }」

## 复制和粘贴。

editor-selection-copied = 已复制所选内容
editor-selection-too-large-to-copy = 选区超过 { $size } MB，无法复制
editor-paste-copied-item = 已复制「{ $name }」
editor-paste-copied-items = 已复制 { $count } 项
editor-paste-cut-copied-across-hosts = 不同主机之间不能移动，已改为复制
editor-paste-cut-item = 已剪切「{ $name }」
editor-paste-cut-items = 已剪切 { $count } 项
editor-paste-copy-failed = 无法复制「{ $name }」：{ $error }
editor-paste-failed = 无法粘贴「{ $name }」：{ $error }
editor-paste-image-save-first = 请先保存此文件，图片将保存到其所在的目录中
editor-paste-image-markdown-only = 图片只能粘贴到 Markdown 文件或文件树中
editor-paste-image-save-failed = 无法把图片保存到「{ $folder }」：{ $error }
editor-paste-image-no-project-root = 无法解析 { "${ProjectRoot}" }：当前文件不在已打开的项目目录内
editor-paste-link-skipped = 粘贴完成前文档已有改动，文件已保存，但未插入链接
editor-paste-clipboard-empty = 剪贴板为空
editor-paste-clipboard-unavailable = 无法写入系统剪贴板
editor-copied-image = 已复制图片
editor-copy-image-failed = 无法复制图片：{ $error }
editor-paste-copy-name = { $stem } 副本{ $ext }
editor-paste-copy-name-numbered = { $stem } 副本 { $number }{ $ext }

editor-show-hex = 以十六进制打开
editor-browse-hex = 以只读十六进制查看
hex-session-changed = 远端连接已断开或更换，请重新打开文件
hex-version-unknown = 无法核对远端文件的修改时间，已暂停读取
editor-search-marketplace = 在插件市场中搜索
editor-encoding-hex = 十六进制
hex-offset = 偏移
hex-page-open = 分页查看 UTF-8
hex-page-label = UTF-8 分页
hex-page-previous = 上一页
hex-page-next = 下一页
hex-page-range = 只读 UTF-8 · 字节 { $start }–{ $end } / { $size }
hex-page-loading = 正在读取本页…
hex-page-selected = 已选中当前页，复制范围仅限本页
hex-page-invalid = 本页包含无效的 UTF-8 或空字节，请切换到十六进制查看
hex-status-offset = 偏移 { $offset }
hex-status-selected = 偏移 { $offset } · 已选 { $count } 字节
hex-copy-too-large = 选中的内容超过 { $limit }，没有复制
hex-copy-failed = 无法读取选中的字节：{ $error }
hex-goto-title = 转到偏移
hex-goto-placeholder = 0x4E、78 或 0x10+8
hex-goto-total = 共 { $size }
editor-readonly-hex = 当前视图只读，无法编辑文件
editor-definition-in-dependencies = 项目中没有「{ $name }」的定义，正在依赖目录中查找…

## HTTP 请求文件。

editor-http-sending = 正在发送请求…
editor-http-cancel = 取消请求
editor-http-cancelled = 已取消请求
editor-http-received = 已收到响应：{ $status }，用时 { $millis } 毫秒
editor-http-failed = 无法发送请求：{ $error }
editor-http-no-request = 光标处未找到请求
editor-http-undefined-variable = 无法发送请求：变量「{ $name }」未定义
editor-http-response-title = 响应：{ $request }
editor-http-binary-body = （二进制内容，{ $size } 字节）
editor-http-body-truncated = （仅显示前 { $shown } 字节，共 { $size } 字节）
editor-http-curl-missing = 未找到 curl
editor-http-too-large = 响应过大

## 美化与压缩 JSON。

editor-json-not-found = 未找到 JSON
editor-json-confirm-size = 预计将生成约 { $size } 的 JSON 文本，继续吗？
editor-json-output-too-large = JSON 结果超出当前平台可表示的文本长度，请缩小选区后重试。
editor-json-confirm-detail = 格式化结果和撤销记录可能占用大量内存。内存不足时请取消并缩小选区。
editor-json-confirm-changed = 文档、选区或格式设置已变化，未执行 JSON 格式化
editor-json-invalid = 无法{ $action ->
        [compact] 压缩
       *[pretty] 美化
    } JSON：第 { $line } 行第 { $column } 列不符合 JSON 语法
editor-json-incomplete = 无法{ $action ->
        [compact] 压缩
       *[pretty] 美化
    } JSON：内容不完整
editor-json-too-deep = 无法{ $action ->
        [compact] 压缩
       *[pretty] 美化
    } JSON：嵌套超过 { $depth } 层
editor-readonly-preview-locked = 预览中的编辑已锁定
editor-lock-preview = 锁定编辑
editor-unlock-preview = 启用编辑
