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
import com.ghosthand.agent.service.KeepAliveForegroundService
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

class MainActivity : ComponentActivity() {
    private val resumeCount = mutableIntStateOf(0)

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
        val lastIpcIssue by ghostHand.lastIpcIssue.collectAsState()
        var pairing by remember { mutableStateOf(Pairing()) }
        var status by remember { mutableStateOf<RootStatus?>(null) }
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
                    status = setup.status()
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
            Text("GhostHand", style = MaterialTheme.typography.headlineMedium)
            Text("Android ${Build.VERSION.RELEASE} · ${Build.MODEL}")
            val snapshot = status?.snapshot
            val rootLabel = when (status?.root) { true -> "已授权"; false -> "未授权"; null -> "待检查" }
            Text("Root $rootLabel · 核心模块${if (status?.installed == true) "已安装" else "待安装"}")
            Text("Core ${if (snapshot?.boolean("online") == true) "在线" else "待连接"}" +
                (snapshot?.string("version")?.takeIf { it.isNotEmpty() }?.let { " · $it" } ?: ""))
            val accessEnabled = KeepAliveForegroundService.accessibilityEnabled(this@MainActivity)
            val overlayAllowed = Settings.canDrawOverlays(this@MainActivity)
            val accessState = when {
                access != null -> "已连接"
                accessEnabled -> "等待系统绑定"
                else -> "未启用"
            }
            Text("无障碍 $accessState · 本地 IPC ${if (connected) "已连接" else "待连接"}")
            Text("应用悬浮窗 ${if (overlayAllowed) "已授权" else "未授权"}")
            lastIpcIssue?.let { Text("最近 IPC 异常：$it", style = MaterialTheme.typography.bodySmall) }
            if (snapshot != null && "battery_pct" in snapshot) {
                val charging = if (snapshot.boolean("charging")) " · 充电中" else ""
                Text("电量 ${snapshot.number("battery_pct")}%$charging")
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedButton(enabled = !busy, onClick = { action("状态已刷新") {} }) { Text("刷新状态") }
                OutlinedButton(enabled = !busy, onClick = {
                    action("核心模块已安装，可以配对") { setup.install() }
                }) { Text("安装核心模块") }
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
            Text("配对后，控制端可通过 Root 工具管理本机。启用无障碍后，可远程操作界面。")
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
            if (busy) LinearProgressIndicator(Modifier.fillMaxWidth())
            if (message.isNotBlank()) Text(message)
        }

        LaunchedEffect(resumeCount.intValue, connected, status?.root) {
            if (status?.root == true) {
                try {
                    repeat(5) {
                        status = setup.status()
                        if (status?.snapshot?.boolean("online") == true || status?.root != true) return@LaunchedEffect
                        delay(1_500)
                    }
                }
                catch (cancelled: CancellationException) { throw cancelled }
                catch (failure: Exception) { message = failure.message ?: "读取状态失败" }
            }
        }
    }
}

@Composable
private fun PairingField(value: String, label: String, change: (String) -> Unit) {
    OutlinedTextField(value, change, Modifier.fillMaxWidth(), label = { Text(label) }, singleLine = true)
}
