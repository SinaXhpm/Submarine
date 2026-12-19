package com.submarine.app

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.net.Uri
import android.os.Build
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.util.Base64
import android.view.WindowManager
import androidx.activity.result.ActivityResult
import androidx.biometric.BiometricManager
import androidx.biometric.BiometricPrompt
import androidx.core.content.ContextCompat
import androidx.fragment.app.FragmentActivity
import app.tauri.annotation.ActivityCallback
import app.tauri.annotation.Command
import app.tauri.annotation.InvokeArg
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSArray
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import java.io.File
import java.io.IOException
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

@InvokeArg
class SaveFileArgs {
  lateinit var path: String
  lateinit var name: String
}

@InvokeArg
class SecureScreenArgs {
  var enabled: Boolean = false
}

@InvokeArg
class KeepAliveArgs {
  var open: Boolean = false
}

@InvokeArg
class ClipboardWriteArgs {
  var text: String = ""
}

@InvokeArg
class QuickUnlockSealArgs {
  lateinit var alias: String
  lateinit var data: String
}

@InvokeArg
class QuickUnlockOpenArgs {
  lateinit var alias: String
  lateinit var sealed: String
  lateinit var iv: String
}

@InvokeArg
class QuickUnlockAliasArgs {
  lateinit var alias: String
}

// USB serial adapters (#479, UsbSerial.kt): what serial.rs sends.
@InvokeArg
class UsbSerialOpenArgs {
  lateinit var port: String
  var baud: Int = 9600
  var dataBits: Int = 8
  var stopBits: Int = 1
  var parity: String = "none"
  var flow: String = "none"
}

@InvokeArg
class UsbSerialIdArgs {
  var id: Int = 0
  var ms: Int = 200
}

@InvokeArg
class UsbSerialWriteArgs {
  var id: Int = 0
  lateinit var data: String
  var ms: Int = 500
}

// The Android pieces the Rust side calls. The page can't call them itself:
// the plugin has no permissions in the app's capabilities, and Tauri refuses
// plugin commands without one.
@TauriPlugin
class SubmarinePlugin(private val activity: Activity) : Plugin(activity) {
  // A file the Rust side copied into cache/export/ for an export, if it is
  // one: anything else is refused, so this can't hand out other app files.
  private fun stagedExport(path: String): File? {
    val file = File(path).canonicalFile
    val dir = File(activity.cacheDir, "export").canonicalFile
    return if (file.parentFile == dir && file.isFile) file else null
  }

  // Export through the system's "Save to" picker (Storage Access Framework):
  // the user picks the place, the app can write to that one document only,
  // and nothing is left in a shared folder unless the user put it there.
  @Command
  fun saveFile(invoke: Invoke) {
    val args = invoke.parseArgs(SaveFileArgs::class.java)
    if (stagedExport(args.path) == null) {
      invoke.reject("Not a staged export")
      return
    }
    val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
      addCategory(Intent.CATEGORY_OPENABLE)
      type = "application/octet-stream"
      putExtra(Intent.EXTRA_TITLE, args.name)
    }
    startActivityForResult(invoke, intent, "saveFileResult")
  }

  @ActivityCallback
  fun saveFileResult(invoke: Invoke, result: ActivityResult) {
    val uri = result.data?.data
    val staged = stagedExport(invoke.parseArgs(SaveFileArgs::class.java).path)
    if (result.resultCode != Activity.RESULT_OK || uri == null || staged == null) {
      invoke.resolve(JSObject().apply { put("saved", false) })
      return
    }
    // Off the main thread: a profile can be a few MB, and the place may be a
    // cloud provider.
    Thread {
      try {
        val out = activity.contentResolver.openOutputStream(uri, "w")
          ?: throw IOException("the chosen place can't be written to")
        out.use { o -> staged.inputStream().use { it.copyTo(o) } }
        invoke.resolve(JSObject().apply {
          put("saved", true)
          put("name", displayName(uri) ?: staged.name)
        })
      } catch (e: Exception) {
        // Don't leave a cut-off copy behind that looks like a good one.
        try { DocumentsContract.deleteDocument(activity.contentResolver, uri) } catch (_: Exception) {}
        invoke.reject("Couldn't write the export: ${e.message}")
      }
    }.start()
  }

  private fun displayName(uri: Uri): String? =
    try {
      activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
        if (c.moveToFirst()) c.getString(0) else null
      }
    } catch (_: Exception) {
      null
    }

  @Command
  fun getSecureScreen(invoke: Invoke) {
    invoke.resolve(JSObject().apply { put("enabled", isSecureScreen(activity)) })
  }

  // "Block screenshots": FLAG_SECURE keeps the window out of screenshots,
  // screen recording, casting and the Recents thumbnail. Kept natively so
  // MainActivity can apply it before the first frame on the next start.
  @Command
  fun setSecureScreen(invoke: Invoke) {
    val enabled = invoke.parseArgs(SecureScreenArgs::class.java).enabled
    prefs(activity).edit().putBoolean(KEY_SECURE_SCREEN, enabled).apply()
    activity.runOnUiThread {
      applySecureScreen(activity, enabled)
      invoke.resolve(JSObject().apply { put("enabled", enabled) })
    }
  }

  // Copy and paste for the page. Android's WebView refuses the page's own
  // clipboard API (navigator.clipboard): a paste said "Clipboard read denied"
  // and the copy buttons did nothing. So both go through the system clipboard
  // here. Android shows its own "pasted from" note on a read (Android 12+).
  @Command
  fun clipboardRead(invoke: Invoke) {
    activity.runOnUiThread {
      try {
        val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        val clip = cm.primaryClip
        val item = if (clip != null && clip.itemCount > 0) clip.getItemAt(0) else null
        val plain = item?.text
        if (item == null || plain != null) {
          invoke.resolve(JSObject().apply { put("text", plain?.toString() ?: "") })
          return@runOnUiThread
        }
        // A clip that points to a file (a content: link) is read from that
        // file, which can take a while: not on the thread that draws the app.
        Thread {
          try {
            val text = item.coerceToText(activity)?.toString() ?: ""
            invoke.resolve(JSObject().apply { put("text", text) })
          } catch (e: Exception) {
            invoke.reject(e.message ?: "The clipboard can't be read")
          }
        }.start()
      } catch (e: Exception) {
        invoke.reject(e.message ?: "The clipboard can't be read")
      }
    }
  }

  @Command
  fun clipboardWrite(invoke: Invoke) {
    val text = invoke.parseArgs(ClipboardWriteArgs::class.java).text
    activity.runOnUiThread {
      try {
        val cm = activity.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        cm.setPrimaryClip(ClipData.newPlainText("Submarine", text))
        invoke.resolve(JSObject())
      } catch (e: Exception) {
        invoke.reject(e.message ?: "The clipboard can't be written")
      }
    }
  }

  // Whether a hardware keyboard is in use: a keyboard cover, or a USB or
  // Bluetooth keyboard. A new terminal takes the focus then (TerminalView),
  // since no on-screen keyboard comes up over the screen. The activity
  // handles keyboard changes itself (configChanges), so its configuration
  // is current when the page asks.
  @Command
  fun hardwareKeyboard(invoke: Invoke) {
    val c = activity.resources.configuration
    val attached = c.keyboard != Configuration.KEYBOARD_NOKEYS &&
      c.hardKeyboardHidden == Configuration.HARDKEYBOARDHIDDEN_NO
    invoke.resolve(JSObject().apply { put("attached", attached) })
  }

  // The networks this device has now, for a server set to use one of them
  // (netcard.rs): each one's handle (the Rust side ties a socket to it with
  // android_setsocknetwork), its kind, interface and addresses, and whether
  // it reaches the internet, as Android checked, and is the one in use.
  @Command
  fun networks(invoke: Invoke) {
    try {
      val cm = activity.getSystemService(Context.CONNECTIVITY_SERVICE) as ConnectivityManager
      val active = cm.activeNetwork
      val list = JSArray()
      @Suppress("DEPRECATION") // allNetworks: the list as it is now, which is what is asked.
      for (n in cm.allNetworks) {
        val caps = cm.getNetworkCapabilities(n) ?: continue
        val link = cm.getLinkProperties(n) ?: continue
        val kind = when {
          caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "vpn"
          caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
          caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
          caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
          caps.hasTransport(NetworkCapabilities.TRANSPORT_BLUETOOTH) -> "bluetooth"
          Build.VERSION.SDK_INT >= 31 && caps.hasTransport(NetworkCapabilities.TRANSPORT_USB) -> "usb"
          else -> "other"
        }
        val addresses = JSArray()
        for (a in link.linkAddresses) {
          a.address.hostAddress?.let { addresses.put(it) }
        }
        list.put(JSObject().apply {
          put("handle", n.networkHandle)
          put("kind", kind)
          put("iface", link.interfaceName ?: "")
          put("addresses", addresses)
          put("internet", caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET))
          put("validated", caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED))
          put("default", n == active)
        })
      }
      invoke.resolve(JSObject().apply { put("networks", list) })
    } catch (e: Exception) {
      invoke.reject(e.message ?: "The networks can't be listed")
    }
  }

  // The keep-alive service runs while a connection is open: the Rust side
  // says when that changes (android_bridge::watch_connections). With a
  // connection open the app asks to show notifications (Android 13+), or the
  // service's notification stays hidden.
  @Command
  fun setKeepAlive(invoke: Invoke) {
    val open = invoke.parseArgs(KeepAliveArgs::class.java).open
    ConnectionKeeperService.setWanted(activity, open)
    if (open) activity.runOnUiThread { (activity as? MainActivity)?.askForNotifications() }
    invoke.resolve(JSObject().apply { put("open", open) })
  }

  // Quick unlock (#166, quick_unlock.rs): the profile's vault key, sealed by
  // an AES key in the Android Keystore that works only right after a strong
  // biometric check, and is dropped when a fingerprint is added. The vault
  // key comes from and goes back to the Rust side only.
  @Command
  fun quickUnlockReady(invoke: Invoke) {
    val ready = BiometricManager.from(activity)
      .canAuthenticate(BiometricManager.Authenticators.BIOMETRIC_STRONG) == BiometricManager.BIOMETRIC_SUCCESS
    invoke.resolve(JSObject().apply { put("ready", ready) })
  }

  @Command
  fun quickUnlockSeal(invoke: Invoke) {
    val args = invoke.parseArgs(QuickUnlockSealArgs::class.java)
    if (!QUICK_UNLOCK_ALIAS.matches(args.alias)) {
      invoke.reject("BAD_ALIAS")
      return
    }
    val cipher = try {
      Cipher.getInstance("AES/GCM/NoPadding").apply { init(Cipher.ENCRYPT_MODE, newQuickUnlockKey(args.alias)) }
    } catch (e: Exception) {
      invoke.reject("KEYSTORE: ${e.message}")
      return
    }
    authenticate(invoke, cipher, "Turn on fingerprint unlock") { c ->
      val data = Base64.decode(args.data, Base64.NO_WRAP)
      try {
        val sealed = c.doFinal(data)
        JSObject().apply {
          put("sealed", Base64.encodeToString(sealed, Base64.NO_WRAP))
          put("iv", Base64.encodeToString(c.iv, Base64.NO_WRAP))
        }
      } finally {
        data.fill(0)
      }
    }
  }

  @Command
  fun quickUnlockOpen(invoke: Invoke) {
    val args = invoke.parseArgs(QuickUnlockOpenArgs::class.java)
    if (!QUICK_UNLOCK_ALIAS.matches(args.alias)) {
      invoke.reject("BAD_ALIAS")
      return
    }
    val key = try { keyStore().getKey(args.alias, null) as? SecretKey } catch (_: Exception) { null }
    if (key == null) {
      invoke.reject("KEY_GONE")
      return
    }
    val cipher = try {
      Cipher.getInstance("AES/GCM/NoPadding").apply {
        init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, Base64.decode(args.iv, Base64.NO_WRAP)))
      }
    } catch (_: KeyPermanentlyInvalidatedException) {
      // A fingerprint was added (or all removed): the key is gone for good.
      deleteQuickUnlockKey(args.alias)
      invoke.reject("KEY_GONE")
      return
    } catch (e: Exception) {
      invoke.reject("KEYSTORE: ${e.message}")
      return
    }
    authenticate(invoke, cipher, "Unlock the profile") { c ->
      val data = c.doFinal(Base64.decode(args.sealed, Base64.NO_WRAP))
      try {
        JSObject().apply { put("data", Base64.encodeToString(data, Base64.NO_WRAP)) }
      } finally {
        data.fill(0)
      }
    }
  }

  @Command
  fun quickUnlockForget(invoke: Invoke) {
    val args = invoke.parseArgs(QuickUnlockAliasArgs::class.java)
    if (QUICK_UNLOCK_ALIAS.matches(args.alias)) deleteQuickUnlockKey(args.alias)
    invoke.resolve(JSObject())
  }

  // BiometricPrompt with the cipher as its CryptoObject: the Keystore lets
  // the cipher work only once the finger was recognised. "Use password"
  // (or Back) is a cancel; the Rust side then asks for the password.
  private fun authenticate(invoke: Invoke, cipher: Cipher, title: String, onOk: (Cipher) -> JSObject) {
    val host = activity as? FragmentActivity
    if (host == null) {
      invoke.reject("NO_ACTIVITY")
      return
    }
    activity.runOnUiThread {
      val prompt = BiometricPrompt(host, ContextCompat.getMainExecutor(activity), object : BiometricPrompt.AuthenticationCallback() {
        override fun onAuthenticationSucceeded(result: BiometricPrompt.AuthenticationResult) {
          val c = result.cryptoObject?.cipher
          if (c == null) {
            invoke.reject("NO_CIPHER")
            return
          }
          try {
            invoke.resolve(onOk(c))
          } catch (e: Exception) {
            invoke.reject("CRYPTO: ${e.message}")
          }
        }

        override fun onAuthenticationError(errorCode: Int, errString: CharSequence) {
          val cancelled = errorCode == BiometricPrompt.ERROR_USER_CANCELED ||
            errorCode == BiometricPrompt.ERROR_NEGATIVE_BUTTON ||
            errorCode == BiometricPrompt.ERROR_CANCELED
          invoke.reject(if (cancelled) "CANCELLED" else "BIOMETRIC: $errString")
        }
      })
      val info = BiometricPrompt.PromptInfo.Builder()
        .setTitle(title)
        .setSubtitle("Submarine")
        .setNegativeButtonText("Use password")
        .setAllowedAuthenticators(BiometricManager.Authenticators.BIOMETRIC_STRONG)
        .build()
      prompt.authenticate(info, BiometricPrompt.CryptoObject(cipher))
    }
  }

  private fun keyStore(): KeyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

  private fun newQuickUnlockKey(alias: String): SecretKey {
    val spec = KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
      .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
      .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
      .setKeySize(256)
      .setUserAuthenticationRequired(true)
      .setInvalidatedByBiometricEnrollment(true)
      .apply {
        // Every use needs a strong biometric (no time window, no device PIN).
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
          setUserAuthenticationParameters(0, KeyProperties.AUTH_BIOMETRIC_STRONG)
        }
      }
      .build()
    val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
    gen.init(spec)
    return gen.generateKey()
  }

  private fun deleteQuickUnlockKey(alias: String) {
    try { keyStore().deleteEntry(alias) } catch (_: Exception) {}
  }

  // ---- USB serial adapters (#479, UsbSerial.kt). Only serial.rs calls these. ----

  @Command
  fun usbSerialPorts(invoke: Invoke) {
    UsbSerial.io.execute {
      try {
        val ports = JSArray()
        for (f in UsbSerial.list(activity)) ports.put(JSObject().apply { put("name", f.name); put("label", f.label) })
        invoke.resolve(JSObject().apply { put("ports", ports) })
      } catch (e: Exception) {
        invoke.reject(e.message ?: "The USB adapters couldn't be listed")
      }
    }
  }

  @Command
  fun usbSerialOpen(invoke: Invoke) {
    val a = invoke.parseArgs(UsbSerialOpenArgs::class.java)
    UsbSerial.io.execute {
      val found = try { UsbSerial.list(activity).firstOrNull { it.name == a.port } } catch (e: Exception) { null }
      if (found == null) {
        invoke.reject("${a.port} isn't plugged in (or Android doesn't know its chip)")
        return@execute
      }
      // Android asks the user once per adapter; the answer comes back on the main thread.
      activity.runOnUiThread {
        try {
          UsbSerial.withPermission(activity, found.driver.device) { granted ->
            if (!granted) {
              invoke.reject("Android's permission to use ${a.port} wasn't given")
              return@withPermission
            }
            UsbSerial.io.execute {
              try {
                val id = UsbSerial.open(activity, found, a.baud, a.dataBits, a.stopBits, a.parity, a.flow)
                invoke.resolve(JSObject().apply { put("id", id) })
              } catch (e: Exception) {
                invoke.reject("Couldn't open ${a.port}: ${e.message}")
              }
            }
          }
        } catch (e: Exception) {
          // Pulled out meanwhile, say: an exception here would end the app.
          invoke.reject("Couldn't open ${a.port}: ${e.message}")
        }
      }
    }
  }

  @Command
  fun usbSerialRead(invoke: Invoke) {
    val a = invoke.parseArgs(UsbSerialIdArgs::class.java)
    UsbSerial.io.execute {
      try {
        val data = UsbSerial.read(a.id, a.ms.coerceIn(10, 2000))
        invoke.resolve(JSObject().apply { put("data", Base64.encodeToString(data, Base64.NO_WRAP)) })
      } catch (e: Exception) {
        invoke.reject(e.message ?: "The adapter is gone")
      }
    }
  }

  @Command
  fun usbSerialWrite(invoke: Invoke) {
    val a = invoke.parseArgs(UsbSerialWriteArgs::class.java)
    UsbSerial.io.execute {
      try {
        // Less than all of it while flow control holds the line: serial.rs sends the rest.
        val written = UsbSerial.write(a.id, Base64.decode(a.data, Base64.NO_WRAP), a.ms.coerceIn(50, 2000))
        invoke.resolve(JSObject().apply { put("written", written) })
      } catch (e: Exception) {
        invoke.reject(e.message ?: "The adapter is gone")
      }
    }
  }

  @Command
  fun usbSerialBreak(invoke: Invoke) {
    val a = invoke.parseArgs(UsbSerialIdArgs::class.java)
    UsbSerial.io.execute {
      try {
        UsbSerial.sendBreak(a.id, a.ms.coerceIn(50, 2000).toLong())
        invoke.resolve(JSObject())
      } catch (e: Exception) {
        invoke.reject("The port couldn't send a break: ${e.message}")
      }
    }
  }

  @Command
  fun usbSerialClose(invoke: Invoke) {
    val a = invoke.parseArgs(UsbSerialIdArgs::class.java)
    UsbSerial.io.execute {
      UsbSerial.close(a.id)
      invoke.resolve(JSObject())
    }
  }

  companion object {
    // The names quick_unlock.rs gives its keys; nothing else is touched.
    private val QUICK_UNLOCK_ALIAS = Regex("^submarine-quick-unlock-[0-9a-f]{32}$")
    private const val PREFS = "submarine"
    private const val KEY_SECURE_SCREEN = "secure_screen"

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    fun isSecureScreen(context: Context): Boolean = prefs(context).getBoolean(KEY_SECURE_SCREEN, false)

    fun applySecureScreen(activity: Activity, enabled: Boolean) {
      if (enabled) {
        activity.window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
      } else {
        activity.window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
      }
    }
  }
}
