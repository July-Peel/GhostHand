package com.ghosthand.agent

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import com.ghosthand.agent.ipc.*
import com.ghosthand.agent.overlay.OverlayPermission
import com.ghosthand.agent.overlay.OverlayWindowHost
import com.ghosthand.agent.overlay.TaskMarqueeOverlay
import com.ghosthand.agent.service.KeepAliveForegroundService
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

class MainActivity : ComponentActivity() {
    private val resumeCount = mutableIntStateOf(0)
    private var preview by mutableStateOf(false)

    override fun onPause() {
        preview = false
        super.onPause()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContent {
            MaterialTheme {
                Surface(Modifier.fillMaxSize()) { PairingScreen() }
            }
        }
    }

    override fun onResume() {
        super.onResume()
        resumeCount.intValue++
        KeepAliveForegroundService.start(this)
    }

    @Composable
    private fun PairingScreen() {
        val setup = remember { RootSetup(applicationContext) }
        val scope = rememberCoroutineScope()
        val access by ghostHand.accessibility.collectAsState()
        val connected by ghostHand.connected.collectAsState()
        val coreVersion by ghostHand.coreVersion.collectAsState()
        val online by ghostHand.coreOnline.collectAsState()
        val taskActive by ghostHand.taskActive.collectAsState()
        val lastIpcIssue by ghostHand.lastIpcIssue.collectAsState()
        var pairing by remember { mutableStateOf(Pairing()) }
        var status by remember { mutableStateOf<RootStatus?>(null) }
        var overlayAllowed by remember { mutableStateOf(Settings.canDrawOverlays(this@MainActivity)) }
        var refresh by remember { mutableIntStateOf(0) }
        var busy by remember { mutableStateOf(false) }
        var scan by remember { mutableStateOf(false) }
        var message by remember { mutableStateOf("") }
        val camera = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed ->
            scan = allowed
            if (!allowed) message = "相机权限未授予，可以手动填写配对信息"
        }
        val notifications = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed ->
            message = if (allowed) "已允许显示任务通知" else "可以在系统设置中开启 GhostHand 通知"
        }

        fun action(success: String, work: suspend () -> Unit) {
            if (busy) return
            busy = true
            message = ""
            scope.launch {
                try {
                    work()
                    refresh++
                    message = success
                } catch (cancelled: CancellationException) {
                    throw cancelled
                } catch (error: Exception) {
                    message = error.message ?: "操作失败"
                } finally {
                    busy = false
                }
            }
        }

        Column(
            Modifier.fillMaxSize().windowInsetsPadding(WindowInsets.safeDrawing)
                .verticalScroll(rememberScrollState()).padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text("GhostHand ${BuildConfig.VERSION_NAME}", style = MaterialTheme.typography.headlineMedium)
            Text("Android ${Build.VERSION.RELEASE} · ${Build.MODEL}")
            val snapshot = status?.snapshot
            val rootLabel = when {
                status?.root == true -> "已授权"
                status?.capabilitiesIncomplete == true -> "权限不完整"
                status?.root == false -> "暂不可用"
                else -> "检查中…"
            }
            val moduleLabel = when {
                status?.root != true -> "待检查"
                status?.installed == true -> "已安装"
                else -> "待安装"
            }
            Text("Root $rootLabel · 核心模块$moduleLabel")
            if (status?.capabilitiesIncomplete == true) {
                Text("检测到 uid=0 但缺少 Root Capabilities（如 KernelSU 自定义配置为空权限）。请在 Root 管理器中将 GhostHand 改为「默认」超级用户配置，然后点「刷新状态」。")
            } else if (status?.root == false) {
                Text("请在 Root 管理器中允许 GhostHand，然后点「刷新状态」重试。")
            }
            val coreLabel = when {
                connected && online == true -> "在线"
                connected && online == false -> "控制端未连接"
                connected -> "本地已连接"
                else -> "待连接"
            }
            Text("Core $coreLabel" + if (connected && coreVersion.isNotBlank()) " · $coreVersion" else "")
            if (connected && coreVersion.isBlank()) {
                Text("当前 Core 未上报版本。请更新核心模块，以支持任务悬浮窗和实时状态。")
            } else if (status?.installed == true && !connected) {
                Text("如果刚升级应用，请一并更新核心模块。已有配对会保留。")
            }
            val accessEnabled = KeepAliveForegroundService.accessibilityEnabled(this@MainActivity)
            val accessState = when {
                access != null -> "已连接"
                accessEnabled -> "等待系统绑定"
                else -> "未启用"
            }
            Text("无障碍 $accessState · 本地 IPC ${if (connected) "已连接" else "待连接"}")
            Text(when {
                overlayAllowed -> "悬浮窗已授权 · 任务时显示控制条和边缘灯"
                access != null -> "应用悬浮窗未授权 · 可使用无障碍悬浮窗"
                else -> "悬浮窗未授权 · 任务控制可通过通知栏使用"
            })
            if (overlayAllowed || access != null) {
                OutlinedButton(enabled = !preview && !taskActive, onClick = { preview = true }) {
                    Text(if (taskActive) "任务执行中" else "测试悬浮窗和边缘灯")
                }
            }
            if (busy || status == null) LinearProgressIndicator(Modifier.fillMaxWidth())
            if (message.isNotBlank()) Text(message)
            if (status?.installed == true) {
                lastIpcIssue?.let { Text("最近 IPC 异常：$it", style = MaterialTheme.typography.bodySmall) }
            }
            if (snapshot != null && "battery_pct" in snapshot) {
                val charging = if (snapshot.boolean("charging")) " · 充电中" else ""
                Text("电量 ${snapshot.number("battery_pct")}%$charging")
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(enabled = !busy, onClick = { message = ""; refresh++ }) { Text("刷新状态") }
                OutlinedButton(enabled = !busy, onClick = {
                    action("核心模块已安装。已配对的设备会自动重连。") { setup.install() }
                }) { Text(if (status?.installed == true) "更新核心模块" else "安装核心模块") }
            }
            OutlinedButton(onClick = { startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS)) }) {
                Text("后台电池设置")
            }
            OutlinedButton(onClick = { startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }) {
                Text("打开无障碍设置")
            }
            if (status?.installed == true && !accessEnabled) {
                OutlinedButton(enabled = !busy, onClick = {
                    action("已启用执行器，等待系统绑定") { setup.enableAccessibility() }
                }) { Text("用 Root 启用执行器") }
            }
            if (!overlayAllowed) {
                if (status?.root == true) {
                    OutlinedButton(enabled = !busy, onClick = {
                        action("悬浮窗已授权") {
                            check(OverlayPermission.ensure(applicationContext, manual = true)) {
                                "系统未允许悬浮窗，请在系统设置中手动开启"
                            }
                        }
                    }) { Text("用 Root 开启悬浮窗") }
                }
                OutlinedButton(onClick = {
                    startActivity(Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:$packageName")))
                }) { Text("允许显示悬浮窗") }
            }
            if (Build.VERSION.SDK_INT >= 33 &&
                ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
                OutlinedButton(onClick = { notifications.launch(Manifest.permission.POST_NOTIFICATIONS) }) {
                    Text("启用任务通知")
                }
            }

            HorizontalDivider()
            Text("设备配对", style = MaterialTheme.typography.titleLarge)
            Text("配对后，控制端将优先通过 Root 执行全部截屏、界面和系统操作；无 Root 时自动回退无障碍。")
            if (scan) {
                QrScanner(this@MainActivity, Modifier.fillMaxWidth().height(240.dp), onScan = { value ->
                    scan = false
                    runCatching { Pairing.scan(value) }
                        .onSuccess { pairing = it; message = "已读取二维码，请核对控制端地址并保存配对" }
                        .onFailure { message = it.message ?: "无法读取设备接入二维码" }
                }, onError = { message = it; scan = false })
                OutlinedButton(onClick = { scan = false }) { Text("关闭扫码") }
            } else {
                OutlinedButton(enabled = !busy, onClick = {
                    if (ContextCompat.checkSelfPermission(this@MainActivity, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) scan = true
                    else camera.launch(Manifest.permission.CAMERA)
                }) { Text("扫描接入二维码") }
            }
            PairingField(pairing.server, "控制端 HTTPS 地址") { pairing = pairing.copy(server = it) }
            OutlinedTextField(
                pairing.key, { pairing = pairing.copy(key = it) }, Modifier.fillMaxWidth(),
                label = { Text("设备接入密钥") }, singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
            )
            PairingField(pairing.fingerprint, "证书指纹（可选）") { pairing = pairing.copy(fingerprint = it) }
            PairingField(pairing.name, "设备名称（可选）") { pairing = pairing.copy(name = it) }
            PairingField(pairing.group, "分组（可选）") { pairing = pairing.copy(group = it) }
            Button(enabled = !busy, onClick = {
                action("配对已保存，Core 正在连接控制端") {
                    setup.pair(pairing)
                    pairing = pairing.copy(key = "")
                }
            }) { Text("保存配对并上线") }
        }

        LaunchedEffect(resumeCount.intValue, refresh) {
            overlayAllowed = Settings.canDrawOverlays(this@MainActivity)
            try {
                val next = setup.status(retryDenied = true)
                status = next
                if (next.root) {
                    overlayAllowed = OverlayPermission.ensure(applicationContext)
                    // Refresh both helper capabilities and an already running task.
                    KeepAliveForegroundService.start(this@MainActivity)
                }
            } catch (cancelled: CancellationException) {
                throw cancelled
            } catch (failure: Exception) {
                message = failure.message ?: "读取状态失败"
            }
        }
        LaunchedEffect(preview, taskActive, access) {
            if (!preview || taskActive) {
                preview = false
                return@LaunchedEffect
            }
            // Local preview only. Its buttons never send a command to Core.
            try {
                for (target in OverlayWindowHost.candidates(applicationContext)) {
                    val overlay = runCatching { TaskMarqueeOverlay(OverlayWindowHost(target)) }.getOrNull() ?: continue
                    try {
                        fun draw(paused: Boolean) {
                            overlay.show(buildJsonObject {
                                put("title", "悬浮窗测试 · 5 秒后关闭")
                                put("state", if (paused) "paused" else "running")
                            }) { action ->
                                if (action == "cancel") preview = false else draw(action == "pause")
                            }
                        }
                        draw(false)
                        if (!overlay.hasWindows) continue
                        delay(5_000)
                        return@LaunchedEffect
                    } finally {
                        overlay.remove()
                    }
                }
                message = "悬浮窗测试失败，请检查系统悬浮窗设置或无障碍服务。"
            } finally {
                preview = false
            }
        }
    }
}

@Composable
private fun PairingField(value: String, label: String, change: (String) -> Unit) {
    OutlinedTextField(value, change, Modifier.fillMaxWidth(), label = { Text(label) }, singleLine = true)
}
