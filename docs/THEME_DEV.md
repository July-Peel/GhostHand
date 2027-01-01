# GhostHand 主题包开发与切换指南

GhostHand 2.0 支持基于静态 SPA 主题包的**全量 UI 热替换**机制（参考 `monitor-probe/monitor` 的主题包规范），同时保留了完整的后端 REST / SSE / WebSocket 接口契约和无头前端 SDK，方便开发者在不修改服务端代码的前提下自由制作与切换不同风格的 Web 界面。

---

## 一、主题包目录与压缩包结构

一个合法的 GhostHand 主题包可以是 `.zip`、`.tar.gz` 或 `.tgz` 压缩包，也可以直接放到服务端的 `GH_THEMES_DIR`（默认 `<GH_DATA_DIR>/themes/`）目录中：

```text
<short>/
├── theme.json          # 必填：主题清单与动态配置项定义
├── preview.png         # 可选：主题预览图（支持 png / webp / jpg / svg）
└── dist/
    ├── index.html      # 必填：SPA 入口文件
    └── assets/...      # 主题静态构建产物（JS / CSS / 字体 / 图标）
```

> 导入压缩包时，支持将 `theme.json` 和 `dist/` 直接放在压缩包根目录，也支持外包一层顶层文件夹（例如 `my-theme/theme.json`）。

---

## 二、`theme.json` 清单规范

```json
{
  "name": "My Custom Theme",
  "short": "my-theme",
  "version": "1.0.0",
  "description": "一句话描述主题风格与特性",
  "author": "Your Name",
  "url": "https://github.com/example/ghosthand-theme-custom",
  "api_version": "1",
  "config": [
    {
      "key": "brand_title",
      "label": "品牌标题",
      "type": "text",
      "default": "GhostHand",
      "description": "显示在导航与登录页的标题文字"
    },
    {
      "key": "nav_layout",
      "label": "导航布局",
      "type": "select",
      "default": "side",
      "options": [
        { "label": "左侧导航", "value": "side" },
        { "label": "顶部导航", "value": "top" }
      ]
    },
    {
      "key": "compact_density",
      "label": "紧凑模式",
      "type": "boolean",
      "default": false
    }
  ]
}
```

### 字段校验规则
- `name`：非空显示名称。
- `short`：唯一主题标识符，仅允许小写字母、数字、`-` 和 `_`（1–48 位），**不能为 `default`**（保留给内置 Maofan 默认主题）。
- `config`：可选配置 Schema 数组，支持 `text`、`select`、`boolean`、`number`、`color` 类型，可在「设置 → 外观与主题」中自动生成可视化表单并持久化到 SQLite。

---

## 三、后端接口契约（同源调用）

### 1. 主题管理与运行时接口
| 方法与路径 | 认证要求 | 说明 |
| :--- | :--- | :--- |
| `GET /api/themes/runtime` | 无需登录（同源） | 返回 `{ active_theme, effective_theme, fallback_active, override_active, manifest, config }`，供登录页和主界面读取主题配置 |
| `GET /api/themes` | 管理员会话 | 列出内置主题与全部已安装磁盘主题 |
| `GET /api/themes/:short/preview` | 管理员会话 | 读取主题预览图 |
| `POST /api/themes/active` | 管理员会话 + CSRF | 切换全局生效主题：`{ "short": "legacy-mantine" }` |
| `POST /api/themes/install` | 最近验证会话 + CSRF | `multipart/form-data`（字段名 `file`）上传 `.zip` / `.tar.gz` / `.tgz`（上限 32 MB） |
| `POST /api/themes/:short/delete` | 最近验证会话 + CSRF | 卸载外部主题（若正在使用则自动回退 `default`） |
| `GET /api/themes/:short/config` | 管理员会话 | 获取指定主题合并默认值后的配置对象 |
| `POST /api/themes/:short/config` | 管理员会话 + CSRF | 保存主题配置：`{ "config": { ... } }` |

### 2. 核心业务接口与无头前端 SDK
所有设备、AI 对话、探针、终端、文件、音乐、配对与设置接口均保持稳定：
- **认证与安全**：`/api/login`、`/api/session`、`/api/session/verify`（处理敏感操作 `HTTP 428` 二次验证）、`/api/session/activity`、`/api/logout`、`/api/security/events`
- **实时流**：`/api/events`（SSE，支持 `Last-Event-ID` 断点续传）、`/api/probes/live`（探针 SSE 实时流）、`/api/devices/:id/terminal/ws`（交互终端 WebSocket）
- **设备与工作台**：`/api/devices*`、`/api/devices/:id/messages*`、`/api/devices/:id/files`、`/api/devices/:id/probe*`、`/api/devices/:id/music/*`、`/api/devices/:id/rdp*`、`/api/devices/:id/ssh*`
- **无头 SDK 复用**：如果你使用 React / TypeScript 开发新主题，可直接复用 [src/sdk/index.ts](../server/web/src/sdk/index.ts)（零 UI 框架依赖，封装了全部 API 请求、CSRF/428 自动重试、SSE 订阅、Zustand 状态库与终端渲染缓冲引擎）。

---

## 四、防自锁安全恢复机制（Escape Hatch）

由于主题包会替换整个 GhostHand Web 工作台，后端内置了四重防自锁保护：

1. **零 JS 安全恢复页**：随时访问 `/_recovery`，无需加载任何主题 JS 即可选择回退或恢复。
2. **强制进入内置管理页**：访问 `/_builtin/settings/appearance`（或 `/_builtin`）会在当前浏览器写入 `gh_theme_override=default` Cookie 并立即加载内置 Maofan 主题。
3. **URL 参数切换**：访问 `/?theme=default` 临时回退内置主题；访问 `/?theme=active` 恢复当前全局启用主题。
4. **服务端环境变量强制兜底**：在部署环境设置 `GH_FORCE_DEFAULT_THEME=true` 并重启服务端，即可强制所有客户端回退至内置 Maofan 默认主题。

---

## 五、CSP 安全约束

后端强制下发严格内容安全策略（见 [limits.rs](../server/src/http/limits.rs)）：
- 禁止外链第三方 CDN 脚本、样式或字体，所有静态资源必须打包在主题 `dist/` 目录内。
- 禁止在 `index.html` 中写内联 `<script>`（如需首屏防闪烁脚本，请使用同源外链如 `/theme-init.js`）。
- 切换主题后无需手动清缓存：非哈希根文件响应头为 `no-cache, must-revalidate`。

---

## 六、内置归档的旧版 Mantine 主题包

项目仓库已将重构前的原版 Mantine UI 打包为 [themes/legacy-mantine-theme.zip](../themes/legacy-mantine-theme.zip)：
1. 进入「系统设置 → 外观与主题」；
2. 点击 **导入主题包**，选择 `themes/legacy-mantine-theme.zip`；
3. 点击 **应用此主题** 即可切换回旧版 Mantine UI；
4. 如需切回 Maofan 默认主题，访问 `/_recovery` 或 `/_builtin/settings/appearance` 切换回 `default` 即可。
