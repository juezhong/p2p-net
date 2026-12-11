package com.p2pnet.android

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.VpnService
import android.os.Build
import android.os.Bundle
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.FileProvider
import java.io.File

class MainActivity : TauriActivity() {
  private var pendingAddress: String? = null

  private val vpnConsent =
    registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
      if (result.resultCode == RESULT_OK) {
        ensureLocalNetworkThenStart()
      } else {
        pendingAddress = null
        nativeVpnDenied("vpn.denied", "用户拒绝 VPN 授权")
      }
    }

  private val notificationPermission =
    registerForActivityResult(ActivityResultContracts.RequestPermission()) {
      // Denial never blocks the foreground service (SPEC §19.5).
    }

  private val localNetworkPermission =
    registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
      nativeLocalNetwork(granted)
      // Denial is a degraded state, never a start failure (SPEC §19.5).
      startVpnServiceNow()
    }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

    // Registers the Activity and JVM for the Rust runtime (SPEC §19.2).
    nativeAttach()
    reportLocalNetwork()
    if (Build.VERSION.SDK_INT >= 33 &&
      checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
    ) {
      notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
    }

    // Back never finishes the activity: a running tunnel stays alive in its
    // foreground service, and the configuration wizard keeps its unsubmitted
    // input (SPEC §19.7). Home-level navigation is "move to background".
    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        moveTaskToBack(true)
      }
    })
  }

  override fun onResume() {
    super.onResume()
    // Permission may have been granted or revoked in system settings.
    reportLocalNetwork()
  }

  /** Called from Rust over JNI: request consent when needed, then start the service. */
  fun startVpnService(localAddress: String) {
    pendingAddress = localAddress
    runOnUiThread {
      val consent = VpnService.prepare(this)
      if (consent != null) {
        vpnConsent.launch(consent)
      } else {
        ensureLocalNetworkThenStart()
      }
    }
  }

  /** Called from Rust over JNI. */
  fun stopVpnService() {
    stopService(Intent(this, P2pVpnService::class.java))
  }

  /** Called from Rust over JNI: share an app-private diagnostics ZIP. */
  fun shareFile(path: String) {
    runOnUiThread {
      val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", File(path))
      val send = Intent(Intent.ACTION_SEND).apply {
        type = "application/zip"
        putExtra(Intent.EXTRA_STREAM, uri)
        addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
      }
      startActivity(Intent.createChooser(send, getString(R.string.diagnostics_share_title)))
    }
  }

  private fun ensureLocalNetworkThenStart() {
    if (Build.VERSION.SDK_INT < 37) {
      startVpnServiceNow()
      return
    }
    if (hasLocalNetwork()) {
      nativeLocalNetwork(true)
      startVpnServiceNow()
      return
    }
    localNetworkPermission.launch(Manifest.permission.ACCESS_LOCAL_NETWORK)
  }

  private fun startVpnServiceNow() {
    val address = pendingAddress
    if (address == null) {
      nativeVpnDenied("vpn.start", "缺少本机地址，请先完成配置")
      return
    }
    startForegroundService(
      Intent(this, P2pVpnService::class.java).putExtra(P2pVpnService.EXTRA_ADDRESS, address),
    )
  }

  private fun hasLocalNetwork(): Boolean =
    Build.VERSION.SDK_INT < 37 ||
      checkSelfPermission(Manifest.permission.ACCESS_LOCAL_NETWORK) ==
      PackageManager.PERMISSION_GRANTED

  private fun reportLocalNetwork() {
    if (Build.VERSION.SDK_INT >= 37) {
      nativeLocalNetwork(hasLocalNetwork())
    }
  }

  private external fun nativeAttach()

  private external fun nativeVpnDenied(code: String, message: String)

  private external fun nativeLocalNetwork(granted: Boolean)
}
