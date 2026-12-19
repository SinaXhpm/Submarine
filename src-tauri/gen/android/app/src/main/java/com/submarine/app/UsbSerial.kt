package com.submarine.app

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.hardware.usb.UsbDevice
import android.hardware.usb.UsbManager
import android.os.Build
import android.os.Process
import android.os.SystemClock
import androidx.core.content.ContextCompat
import androidx.core.content.IntentCompat
import com.hoho.android.usbserial.driver.SerialTimeoutException
import com.hoho.android.usbserial.driver.UsbSerialDriver
import com.hoho.android.usbserial.driver.UsbSerialPort
import com.hoho.android.usbserial.driver.UsbSerialProber
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.util.Locale
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

// USB serial adapters on Android (#479), through usb-serial-for-android (FTDI, CP210x, CH34x, Prolific, CDC-ACM).
// Only Rust calls these (serial.rs, `android`), through SubmarinePlugin's usbSerial* commands. A port is named
// "usb:VVVV:PPPP" (vendor and product, hex), with "#2", "#3" when more of the same are plugged in, and "/N" for
// the Nth port of an adapter that has several: the same name each time it is plugged in, unlike the system's
// /dev/bus/usb path. Android asks the user once per adapter before an app may open it.
object UsbSerial {
  private const val ACTION_PERMISSION = "com.submarine.app.USB_SERIAL_PERMISSION"
  /** At most this much goes to serial.rs per read. */
  private const val READ_MAX = 64 * 1024
  private val open = ConcurrentHashMap<Int, Port>()
  private val nextId = AtomicInteger(1)
  // Calls that wait (opening, writing) run on these threads, never on the main one.
  val io = Executors.newCachedThreadPool()

  data class Found(val name: String, val label: String?, val driver: UsbSerialDriver, val portIndex: Int)

  /**
   * An open port and its reader. The reader thread waits on the adapter all the time and keeps what comes in
   * until serial.rs asks for it: a read with a time limit (bulkTransfer) drops what was coming in when the
   * limit runs out, and a gap between reads lets the adapter's small buffer overflow. The library's own
   * SerialInputOutputManager reads the same way.
   */
  private class Port(val port: UsbSerialPort, name: String) {
    // Bounded: when the terminal falls behind, the reader waits, and the adapter's buffer (or its flow
    // control) holds the rest back, as a computer's driver does.
    val got = LinkedBlockingQueue<ByteArray>(1024)
    @Volatile var closed = false
    /** Why the reader stopped (the adapter pulled out); null while it runs. */
    @Volatile var ended: String? = null
    val reader = Thread({ readAll() }, name).apply { isDaemon = true }

    private fun readAll() {
      try { Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO) } catch (_: Exception) {}
      try {
        // One packet at a time, with no time limit (a close ends the wait), as the library's manager does.
        val buf = ByteArray(port.readEndpoint.maxPacketSize)
        while (!closed) {
          val n = port.read(buf, 0)
          if (n > 0) got.put(buf.copyOf(n))
        }
      } catch (_: InterruptedException) {
      } catch (e: Exception) {
        if (!closed) ended = e.message ?: "The adapter is gone"
      } finally {
        if (ended == null) ended = "The port is closed"
      }
    }
  }

  private fun manager(context: Context) = context.getSystemService(Context.USB_SERVICE) as UsbManager

  /** The adapters plugged in now, each port with its name. */
  fun list(context: Context): List<Found> {
    val drivers = UsbSerialProber.getDefaultProber().findAllDrivers(manager(context))
      .sortedBy { it.device.deviceName }
    val seen = HashMap<String, Int>()
    val out = ArrayList<Found>()
    for (driver in drivers) {
      val d = driver.device
      val base = String.format(Locale.ROOT, "usb:%04x:%04x", d.vendorId, d.productId)
      val n = (seen[base] ?: 0) + 1
      seen[base] = n
      val stem = if (n > 1) "$base#$n" else base
      val label = (d.productName ?: driver.javaClass.simpleName.removeSuffix("SerialDriver")).trim().ifEmpty { null }
      driver.ports.forEachIndexed { i, _ ->
        out.add(Found(if (driver.ports.size > 1) "$stem/$i" else stem, label, driver, i))
      }
    }
    return out
  }

  /** Asks Android for the user's OK to open `device` (once per adapter), then calls `done`. */
  fun withPermission(context: Context, device: UsbDevice, done: (Boolean) -> Unit) {
    val app = context.applicationContext
    val manager = manager(app)
    if (manager.hasPermission(device)) {
      done(true)
      return
    }
    val receiver = object : BroadcastReceiver() {
      override fun onReceive(c: Context, intent: Intent) {
        if (intent.action != ACTION_PERMISSION) return
        // Every waiting open hears each answer: two tabs may ask for two adapters at once.
        val about = IntentCompat.getParcelableExtra(intent, UsbManager.EXTRA_DEVICE, UsbDevice::class.java)
        if (about != null && about.deviceName != device.deviceName) return
        try { app.unregisterReceiver(this) } catch (_: IllegalArgumentException) {}
        done(intent.getBooleanExtra(UsbManager.EXTRA_PERMISSION_GRANTED, false) && manager.hasPermission(device))
      }
    }
    // Only this app's own broadcast (the PendingIntent below) reaches it.
    ContextCompat.registerReceiver(app, receiver, IntentFilter(ACTION_PERMISSION), ContextCompat.RECEIVER_NOT_EXPORTED)
    try {
      // Mutable: the system adds the answer to it. Ours only (setPackage).
      val flags = if (Build.VERSION.SDK_INT >= 31) PendingIntent.FLAG_MUTABLE else 0
      val ask = PendingIntent.getBroadcast(app, 0, Intent(ACTION_PERMISSION).setPackage(app.packageName), flags)
      manager.requestPermission(device, ask)
    } catch (e: Exception) {
      try { app.unregisterReceiver(receiver) } catch (_: IllegalArgumentException) {}
      throw e
    }
  }

  /** Opens `found` with the line settings; returns its id. */
  @Throws(IOException::class)
  fun open(context: Context, found: Found, baud: Int, dataBits: Int, stopBits: Int, parity: String, flow: String): Int {
    val connection = manager(context).openDevice(found.driver.device) ?: throw IOException("Android didn't open the adapter")
    val port = found.driver.ports[found.portIndex]
    try {
      port.open(connection)
      port.setParameters(
        baud,
        dataBits,
        if (stopBits == 2) UsbSerialPort.STOPBITS_2 else UsbSerialPort.STOPBITS_1,
        when (parity) {
          "odd" -> UsbSerialPort.PARITY_ODD
          "even" -> UsbSerialPort.PARITY_EVEN
          else -> UsbSerialPort.PARITY_NONE
        },
      )
      val wanted = when (flow) {
        "hardware" -> UsbSerialPort.FlowControl.RTS_CTS
        "software" -> UsbSerialPort.FlowControl.XON_XOFF
        else -> UsbSerialPort.FlowControl.NONE
      }
      if (wanted != UsbSerialPort.FlowControl.NONE) {
        if (!port.getSupportedFlowControl().contains(wanted)) {
          throw IOException(if (wanted == UsbSerialPort.FlowControl.RTS_CTS) "This adapter can't do RTS/CTS flow control" else "This adapter can't do XON/XOFF flow control")
        }
        port.setFlowControl(wanted)
      }
      // A console expects these up, as a desktop terminal leaves them.
      try { port.setDTR(true) } catch (_: Exception) {}
      if (wanted != UsbSerialPort.FlowControl.RTS_CTS) try { port.setRTS(true) } catch (_: Exception) {}
    } catch (e: Exception) {
      try { port.close() } catch (_: Exception) {}
      try { connection.close() } catch (_: Exception) {}
      throw if (e is IOException) e else IOException(e.message ?: "The adapter couldn't be set up")
    }
    val id = nextId.getAndIncrement()
    val p = Port(port, "usb-serial-$id")
    open[id] = p
    p.reader.start()
    return id
  }

  private fun port(id: Int) = open[id] ?: throw IOException("The port is closed")

  /** What came in since the last call, waiting up to `ms` for some; empty when nothing did. */
  @Throws(IOException::class)
  fun read(id: Int, ms: Int): ByteArray {
    val p = port(id)
    val first = p.got.poll(ms.toLong(), TimeUnit.MILLISECONDS)
    if (first == null) {
      // The reader stopped (pulled out), and all it took in has gone out.
      val why = p.ended
      if (why != null && p.got.isEmpty()) throw IOException(why)
      return ByteArray(0)
    }
    if (p.got.isEmpty()) return first
    val out = ByteArrayOutputStream(first.size * 4)
    out.write(first, 0, first.size)
    while (out.size() < READ_MAX) {
      val more = p.got.poll() ?: break
      out.write(more, 0, more.size)
    }
    return out.toByteArray()
  }

  /** Writes `data`, waiting up to `ms`; returns how much went out (less while flow control holds the line). */
  @Throws(IOException::class)
  fun write(id: Int, data: ByteArray, ms: Int): Int {
    val p = port(id)
    val started = SystemClock.elapsedRealtime()
    return try {
      p.port.write(data, ms)
      data.size
    } catch (e: SerialTimeoutException) {
      // The library reports any failed transfer this way. Held back by flow control, it waited the time out;
      // failing at once with nothing sent is an error (as on a computer), not something to try again.
      if (e.bytesTransferred == 0 && SystemClock.elapsedRealtime() - started < ms / 2) throw IOException(e.message ?: "The adapter didn't take the data")
      e.bytesTransferred
    }
  }

  /** Holds the line in break for `ms`. */
  @Throws(IOException::class)
  fun sendBreak(id: Int, ms: Long) {
    val p = port(id).port
    p.setBreak(true)
    try { Thread.sleep(ms) } finally { p.setBreak(false) }
  }

  fun close(id: Int) {
    val p = open.remove(id) ?: return
    p.closed = true
    // Closing ends the reader's wait on the adapter; the interrupt, its wait for room in `got`.
    try { p.port.close() } catch (_: Exception) {}
    p.reader.interrupt()
  }
}
