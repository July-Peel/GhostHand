package com.ghosthand.agent

import android.app.Application
import android.content.Context
import com.ghosthand.agent.service.GhostHandAccessibilityService
import com.topjohnwu.superuser.Shell
import kotlinx.coroutines.flow.MutableStateFlow

class GhostHandApp : Application() {
    val accessibility = MutableStateFlow<GhostHandAccessibilityService?>(null)
    val windowEvents = MutableStateFlow(0L)
    val connected = MutableStateFlow(false)
    val coreVersion = MutableStateFlow("")
    val coreOnline = MutableStateFlow<Boolean?>(null)
    val taskActive = MutableStateFlow(false)
    val lastIpcIssue = MutableStateFlow<String?>(null)

    override fun onCreate() {
        super.onCreate()
        Shell.setDefaultBuilder(Shell.Builder.create().setTimeout(15))
    }
}

internal val Context.ghostHand: GhostHandApp
    get() = applicationContext as GhostHandApp
