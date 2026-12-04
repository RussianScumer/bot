package ru.vasiavoron.tutor.push

import android.app.Activity
import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.webkit.WebView
import androidx.core.app.ActivityCompat
import app.tauri.PermissionState
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.Permission
import app.tauri.annotation.PermissionCallback
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Channel
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging

@InvokeArg
class SetEventHandlerArgs {
    lateinit var handler: Channel
}

@TauriPlugin(
    permissions = [
        Permission(
            alias = "notifications",
            strings = ["android.permission.POST_NOTIFICATIONS"]
        )
    ]
)
class PushPlugin(private val activity: Activity) : Plugin(activity) {
    companion object {
        var instance: PushPlugin? = null
        const val PREFS = "push"
        const val KEY_TOKEN = "fcm_token"
        const val CHANNEL_ID = "default"
    }

    private var channel: Channel? = null

    override fun load(webView: WebView) {
        instance = this
        super.load(webView)
        createNotificationChannel()
    }

    @Command
    fun setEventHandler(invoke: Invoke) {
        val args = invoke.parseArgs(SetEventHandlerArgs::class.java)
        channel = args.handler
        invoke.resolve()
        flushBufferedToken()
    }

    @Command
    fun getToken(invoke: Invoke) {
        val context = activity.applicationContext
        if (FirebaseApp.getApps(context).isEmpty()) {
            invoke.reject("Firebase not configured")
            return
        }
        val messaging = try {
            FirebaseMessaging.getInstance()
        } catch (e: IllegalStateException) {
            invoke.reject("Firebase not configured")
            return
        }
        messaging.token.addOnCompleteListener { task ->
            if (!task.isSuccessful) {
                invoke.reject("Failed to get FCM token: ${task.exception?.message ?: "unknown error"}")
                return@addOnCompleteListener
            }
            val token = task.result
            if (token.isNullOrEmpty()) {
                invoke.reject("Firebase not configured")
                return@addOnCompleteListener
            }
            storeToken(context, token)
            val result = JSObject()
            result.put("token", token)
            invoke.resolve(result)
        }
    }

    @Command
    fun requestPermission(invoke: Invoke) {
        val granted = Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ActivityCompat.checkSelfPermission(
                activity,
                android.Manifest.permission.POST_NOTIFICATIONS
            ) == PackageManager.PERMISSION_GRANTED
        if (granted) {
            resolvePermission(invoke, true)
            return
        }
        requestPermissionForAlias("notifications", invoke, "permissionResult")
    }

    @PermissionCallback
    fun permissionResult(invoke: Invoke) {
        resolvePermission(
            invoke,
            getPermissionStates()["notifications"] == PermissionState.GRANTED
        )
    }

    internal fun onTokenRefreshed(token: String) {
        storeToken(activity.applicationContext, token)
        sendTokenEvent(token)
    }

    private fun resolvePermission(invoke: Invoke, granted: Boolean) {
        val result = JSObject()
        result.put("status", if (granted) "granted" else "denied")
        invoke.resolve(result)
    }

    private fun storeToken(context: Context, token: String) {
        context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_TOKEN, token)
            .apply()
    }

    private fun sendTokenEvent(token: String) {
        val handler = channel ?: return
        val payload = JSObject()
        payload.put("token", token)
        handler.send(payload)
    }

    private fun flushBufferedToken() {
        val token = activity.applicationContext
            .getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .getString(KEY_TOKEN, null)
            ?: return
        if (token.isNotEmpty()) {
            sendTokenEvent(token)
        }
    }

    private fun createNotificationChannel() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
        val manager =
            activity.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_ID,
                "Уведомления",
                NotificationManager.IMPORTANCE_HIGH
            )
        )
    }
}