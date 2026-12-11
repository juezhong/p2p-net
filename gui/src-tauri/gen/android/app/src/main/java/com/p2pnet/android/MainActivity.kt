package com.p2pnet.android

import android.content.Intent
import android.net.VpnService
import android.os.Bundle
import androidx.activity.OnBackPressedCallback
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts

class MainActivity : TauriActivity() {
  private var pendingAddress: String? = null

  private val vpnConsent =
    registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
      if (result.resultCode == RESULT_OK) {
        startVpnServiceNow()
      } else {
        pendingAddress = null
        nativeVpnDenied("vpn.denied", "用户拒绝 VPN 授权")
      }
    }

  override fun onCreate(savedInstanceState: Bundle?) {
    enableEdgeToEdge()
    super.onCreate(savedInstanceState)

    // Registers the Activity and JVM for the Rust runtime (SPEC §19.2).
    nativeAttach()

    // Back never finishes the activity: a running tunnel stays alive in its
    // foreground service, and the configuration wizard keeps its unsubmitted
    // input (SPEC §19.7). Home-level navigation is "move to background".
    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        moveTaskToBack(true)
      }
    })
  }

  /** Called from Rust over JNI: request consent when needed, then start the service. */
  fun startVpnService(localAddress: String) {
    pendingAddress = localAddress
    runOnUiThread {
      val consent = VpnService.prepare(this)
      if (consent != null) {
        vpnConsent.launch(consent)
      } else {
        startVpnServiceNow()
      }
    }
  }

  /** Called from Rust over JNI. */
  fun stopVpnService() {
    stopService(Intent(this, P2pVpnService::class.java))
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

  private external fun nativeAttach()

  private external fun nativeVpnDenied(code: String, message: String)
}
