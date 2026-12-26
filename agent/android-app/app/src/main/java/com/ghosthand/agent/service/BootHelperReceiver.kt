package com.ghosthand.agent.service

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

class BootHelperReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        KeepAliveForegroundService.start(context)
    }
}
