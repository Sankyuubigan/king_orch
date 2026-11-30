package com.kingorch.app.runkeeper

import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.IBinder
import androidx.core.app.NotificationCompat

/**
 * C7 (PRP 261128_0153): foreground service типа dataSync — живёт ТОЛЬКО пока
 * идёт прогон чата. Постоянной работы в фоне нет: Rust-плагин зовёт start/stop
 * вокруг хода (ChatController.setProcessingState — SSOT).
 *
 * Android 14/15: dataSync ограничен 6 ч/24 ч — при исчерпании система вызывает
 * onTimeout() и принудительно снимает сервис; здесь — штатная остановка,
 * никаких удерживающих трюков (честность против системы).
 */
class RunKeeperService : Service() {

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        startInForeground()
        return START_NOT_STICKY
    }

    private fun startInForeground() {
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            manager.createNotificationChannel(
                NotificationChannel(
                    CHANNEL_ID,
                    "Идёт обработка запроса",
                    NotificationManager.IMPORTANCE_LOW
                )
            )
        }
        val notification = NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("King Orch")
            .setContentText("Идёт обработка запроса…")
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setOngoing(true)
            .build()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(
                NOTIFICATION_ID,
                notification,
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            )
        } else {
            startForeground(NOTIFICATION_ID, notification)
        }
    }

    /**
     * Android 14 (API 34)+: исчерпан лимит dataSync — система останавливает
     * сервис. Двухарговая версия (API 35) по умолчанию делегирует сюда.
     * Честная остановка: ход может прерваться системой — это её решение,
     * мы не удерживаем процесс.
     */
    override fun onTimeout(startId: Int) {
        stopSelf()
    }

    override fun onDestroy() {
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }

    companion object {
        const val CHANNEL_ID = "king_orch_run_keeper"
        const val NOTIFICATION_ID = 4711
    }
}
