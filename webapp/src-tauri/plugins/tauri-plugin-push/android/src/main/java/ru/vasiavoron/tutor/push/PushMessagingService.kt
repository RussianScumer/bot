package ru.vasiavoron.tutor.push

import android.annotation.SuppressLint
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

private const val SITE_BASE = "https://site.vasiavoron.ru"

class PushMessagingService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        val plugin = PushPlugin.instance
        if (plugin != null) {
            plugin.onTokenRefreshed(token)
        } else {
            getSharedPreferences(PushPlugin.PREFS, Context.MODE_PRIVATE)
                .edit()
                .putString(PushPlugin.KEY_TOKEN, token)
                .apply()
        }
    }

    override fun onMessageReceived(message: RemoteMessage) {
        val data = message.data
        val body = data["body"] ?: return
        val title = data["title"] ?: "Приложение"
        val route = data["route"]?.takeIf { it.isNotEmpty() } ?: "/"
        show(title, body, if (route.startsWith("/")) route else "/$route")
    }

    @SuppressLint("MissingPermission")
    private fun show(title: String, body: String, route: String) {
        val intent = Intent(Intent.ACTION_VIEW, Uri.parse("$SITE_BASE/#$route")).apply {
            setPackage(packageName)
            addCategory(Intent.CATEGORY_DEFAULT)
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP)
        }
        val notificationId = (System.currentTimeMillis() % Int.MAX_VALUE).toInt()
        val pendingIntent = PendingIntent.getActivity(
            this,
            notificationId,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE
        )
        // `ic_launcher_foreground` is a plain drawable; the adaptive `ic_launcher`
        // mipmap is not safe as a notification small icon on all Android versions.
        val smallIcon = resources
            .getIdentifier("ic_launcher_foreground", "drawable", packageName)
            .takeIf { it != 0 } ?: applicationInfo.icon
        val notification = NotificationCompat.Builder(this, PushPlugin.CHANNEL_ID)
            .setSmallIcon(smallIcon)
            .setContentTitle(title)
            .setContentText(body)
            .setStyle(NotificationCompat.BigTextStyle().bigText(body))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setAutoCancel(true)
            .setContentIntent(pendingIntent)
            .build()
        NotificationManagerCompat.from(this).notify(notificationId, notification)
    }
}