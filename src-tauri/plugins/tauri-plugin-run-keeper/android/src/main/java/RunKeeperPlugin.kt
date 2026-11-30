package com.kingorch.app.runkeeper

import android.app.Activity
import android.content.Intent
import androidx.core.content.ContextCompat
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.Plugin

@TauriPlugin
class RunKeeperPlugin(private val activity: Activity) : Plugin(activity) {

    @Command
    fun start(invoke: Invoke) {
        try {
            val context = activity.applicationContext
            val intent = Intent(context, RunKeeperService::class.java)
            ContextCompat.startForegroundService(context, intent)
            invoke.resolve()
        } catch (e: Exception) {
            invoke.reject(e.message ?: "Не удалось запустить foreground service")
        }
    }

    @Command
    fun stop(invoke: Invoke) {
        try {
            val context = activity.applicationContext
            val intent = Intent(context, RunKeeperService::class.java)
            // Не запущен → false, безвредно: идемпотентный стоп.
            context.stopService(intent)
            invoke.resolve()
        } catch (e: Exception) {
            invoke.reject(e.message ?: "Не удалось остановить foreground service")
        }
    }
}
