package com.p2pnet.android

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.VpnService
import android.os.Build
import android.os.ParcelFileDescriptor
import android.system.OsConstants

/**
 * The Android half of the tunnel (SPEC §19.3): consent, foreground service and
 * the TUN interface. The fd leaves Kotlin ownership at `detachFd()`; Rust
 * reads and writes it from then on, and dropping it closes the interface.
 */
class P2pVpnService : VpnService() {
  private val networkCallback =
    object : ConnectivityManager.NetworkCallback() {
      override fun onAvailable(network: Network) {
        nativeNetworkChanged()
      }

      override fun onLost(network: Network) {
        nativeNetworkChanged()
      }
    }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    if (intent?.action == ACTION_DISCONNECT) {
      nativeDisconnectRequested()
      stopSelf()
      return START_NOT_STICKY
    }
    createChannel()
    val notification = buildNotification()
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
      startForeground(
        NOTIFICATION_ID,
        notification,
        ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE,
      )
    } else {
      startForeground(NOTIFICATION_ID, notification)
    }

    val address = intent?.getStringExtra(EXTRA_ADDRESS)
    if (address == null) {
      nativeEngineFailed("vpn.start", "缺少本机地址，请先完成配置")
      stopSelf()
      return START_NOT_STICKY
    }

    // Only the split route, no default route and no DNS (SPEC §19.3).
    val builder = Builder()
      .setSession("p2p-net")
      .addAddress(address, 24)
      .addRoute("10.77.0.0", 24)
      .setMtu(1160)
      .setBlocking(false)
      .allowFamily(OsConstants.AF_INET6)
    try {
      // Keeps the app's own QUIC/STUN/gateway-mapping sockets outside the VPN.
      builder.addDisallowedApplication(packageName)
    } catch (_: Exception) {
      // Never fall back to routing the app's own sockets into the tunnel.
    }

    val descriptor: ParcelFileDescriptor? = builder.establish()
    if (descriptor == null) {
      nativeEngineFailed("vpn.establish", "无法建立 TUN 接口（可能被其他 VPN 占用）")
      stopSelf()
      return START_NOT_STICKY
    }

    // Ownership transfers to Rust here; Java must never close this fd again.
    val fd = descriptor.detachFd()
    try {
      // Re-baseline the UI when the default network changes (SPEC §19.5).
      (getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager)
        .registerDefaultNetworkCallback(networkCallback)
    } catch (_: Exception) {
      // Without the callback the link layer still reconnects; the UI just
      // refreshes on the next command.
    }
    nativeEngineStart(fd, filesDir.absolutePath, Build.MODEL)
    return START_STICKY
  }

  override fun onRevoke() {
    nativeRevoked()
    stopSelf()
    super.onRevoke()
  }

  override fun onDestroy() {
    try {
      (getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager)
        .unregisterNetworkCallback(networkCallback)
    } catch (_: Exception) {
      // Already unregistered or never registered.
    }
    stopForeground(STOP_FOREGROUND_REMOVE)
    super.onDestroy()
  }

  private fun createChannel() {
    val manager = getSystemService(NotificationManager::class.java)
    if (manager.getNotificationChannel(CHANNEL_ID) == null) {
      manager.createNotificationChannel(
        NotificationChannel(
          CHANNEL_ID,
          getString(R.string.vpn_channel_name),
          NotificationManager.IMPORTANCE_LOW,
        ),
      )
    }
  }

  private fun buildNotification(): Notification {
    val open = PendingIntent.getActivity(
      this,
      0,
      Intent(this, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
      PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )
    return Notification.Builder(this, CHANNEL_ID)
      .setContentTitle(getString(R.string.vpn_notification_title))
      .setContentText(getString(R.string.vpn_notification_text))
      .setSmallIcon(R.mipmap.ic_launcher)
      .setContentIntent(open)
      .setOngoing(true)
      .setOnlyAlertOnce(true)
      .setCategory(Notification.CATEGORY_SERVICE)
      .addAction(
        0,
        getString(R.string.vpn_action_disconnect),
        PendingIntent.getService(
          this,
          1,
          Intent(this, P2pVpnService::class.java).setAction(ACTION_DISCONNECT),
          PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        ),
      )
      .build()
  }

  private external fun nativeEngineStart(fd: Int, dataDir: String, hostname: String)

  private external fun nativeEngineFailed(code: String, message: String)

  private external fun nativeRevoked()

  private external fun nativeNetworkChanged()

  private external fun nativeDisconnectRequested()

  companion object {
    const val EXTRA_ADDRESS = "localAddress"
    private const val CHANNEL_ID = "p2p-net-vpn"
    private const val ACTION_DISCONNECT = "com.p2pnet.android.DISCONNECT"
    private const val NOTIFICATION_ID = 1001
  }
}
