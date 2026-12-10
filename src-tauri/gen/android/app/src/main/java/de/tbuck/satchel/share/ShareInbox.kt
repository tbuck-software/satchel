package de.tbuck.satchel.share

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

/** One staged share, ready to hand to Rust. Files live under `cacheDir/share-inbox`. */
class StagedShare(
  val token: String,
  val subject: String?,
  val text: String?,
  val to: List<String>,
  val cc: List<String>,
  val bcc: List<String>,
  val files: List<StagedFile>,
  val rejected: List<RejectedFile>,
  /** Streams past the per-share cap, never opened. */
  val omitted: Int = 0,
  /** Queued shares evicted before this one; set when it is handed over. */
  var droppedShares: Int = 0,
) {
  fun toJson(): JSONObject = JSONObject().apply {
    put("pending", true)
    put("token", token)
    put("omitted", omitted)
    put("droppedShares", droppedShares)
    put("subject", subject ?: JSONObject.NULL)
    put("text", text ?: JSONObject.NULL)
    put("to", JSONArray(to))
    put("cc", JSONArray(cc))
    put("bcc", JSONArray(bcc))
    put("files", JSONArray(files.map {
      JSONObject().put("path", it.path).put("name", it.name).put("mimeType", it.mimeType).put("size", it.size)
    }))
    put("rejected", JSONArray(rejected.map {
      JSONObject().put("name", it.name).put("reason", it.reason).put("usedBytes", it.usedBytes)
    }))
  }
}

/** Rebuilds a share from its `share.json`, re-rooting file paths into [directory]. */
internal fun stagedShareFromJson(json: JSONObject, directory: File): StagedShare? {
  val token = json.optString("token")
  if (token != directory.name) return null
  fun strings(key: String) = json.optJSONArray(key)?.let { a -> (0 until a.length()).map { a.getString(it) } }.orEmpty()
  val files = json.optJSONArray("files")?.let { a ->
    (0 until a.length()).mapNotNull { i ->
      val o = a.getJSONObject(i)
      val file = File(directory, File(o.getString("path")).name)
      if (file.isFile) StagedFile(file.absolutePath, o.getString("name"), o.getString("mimeType"), file.length()) else null
    }
  }.orEmpty()
  val rejected = json.optJSONArray("rejected")?.let { a ->
    (0 until a.length()).map { i ->
      val o = a.getJSONObject(i)
      RejectedFile(o.getString("name"), o.getString("reason"), o.optLong("usedBytes"))
    }
  }.orEmpty()
  return StagedShare(
    token,
    json.optString("subject").takeIf { it.isNotEmpty() && !json.isNull("subject") },
    json.optString("text").takeIf { it.isNotEmpty() && !json.isNull("text") },
    strings("to"), strings("cc"), strings("bcc"), files, rejected, json.optInt("omitted"),
  )
}

class StagedFile(val path: String, val name: String, val mimeType: String, val size: Long)

/** `reason` is `tooLarge`, `totalExceeded` or `readFailed`; the frontend maps it to a message. */
class RejectedFile(val name: String, val reason: String, val usedBytes: Long = 0)

/**
 * Copies shared streams into app-private storage and queues the result.
 *
 * Another app's `content://` grant lasts only while this task is alive, so the
 * copy starts the moment the intent arrives. Rust reads the copies; the webview
 * never sees a path (and its fs scope does not cover this folder).
 */
object ShareInbox {
  const val DIRECTORY = "share-inbox"
  private const val MAX_QUEUED = 5
  private const val STALE_AFTER_MS = 24L * 60 * 60 * 1000

  private val executor = Executors.newSingleThreadExecutor { Thread(it, "satchel-share-stage").apply { isDaemon = true } }
  private const val METADATA = "share.json"
  /** Marks a handed-over share on disk, so a new process holds on to it too. */
  private const val CLAIMED = "claimed"
  private val tokenPattern = Regex("^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
  /** The only source of truth: a share stays here, and on disk, until it is acknowledged. */
  private val queue = ArrayDeque<StagedShare>()
  /** Peeked and not yet acknowledged: the webview holds these, so nothing removes them. */
  private val handedOver = mutableSetOf<String>()
  private var inbox: File? = null
  private val restored = AtomicBoolean(false)
  private var listener: (() -> Unit)? = null

  /** Parse on the caller's thread (the intent is only valid there), copy on a worker. */
  fun capture(context: Context, intent: Intent?) {
    val app = context.applicationContext
    val parsed = ShareIntent.parse(intent, "${app.packageName}.fileprovider") ?: return
    executor.execute {
      val staged = runCatching { stage(app, parsed) }.getOrNull() ?: return@execute
      synchronized(this) {
        var dropped = 0
        while (queue.size >= MAX_QUEUED) {
          val oldest = queue.firstOrNull { it.token !in handedOver } ?: break
          queue.remove(oldest)
          deleteStaged(context, oldest.token)
          dropped++
        }
        queue.addLast(staged)
        // Reported with the share that is handed over next.
        queue.first { it.token !in handedOver }.droppedShares += dropped
      }
      synchronized(this) { listener }?.invoke()
    }
  }

  /** The oldest share not in [skip], left in place: only [acknowledge] removes it. */
  @Synchronized
  fun peek(skip: Collection<String> = emptyList()): StagedShare? =
    queue.firstOrNull { it.token !in skip }?.also { share ->
      handedOver.add(share.token)
      inbox?.let { root -> runCatching { File(File(root, share.token), CLAIMED).createNewFile() } }
    }

  /** The composer has the content. Unknown or repeated tokens are a no-op. */
  fun acknowledge(context: Context, token: String) {
    if (!tokenPattern.matches(token)) return
    synchronized(this) {
      queue.removeAll { it.token == token }
      handedOver.remove(token)
    }
    deleteStaged(context, token)
  }

  /**
   * Called on every launch. Intent capture is for a fresh launch only, but a
   * process that died and came back always has a recreated Activity, and the
   * shares staged before the death are still on disk.
   */
  fun onLaunch(context: Context, intent: Intent?, fresh: Boolean) {
    // Before the capture: what already waits stays ahead of it in the queue.
    if (restored.compareAndSet(false, true)) runCatching { restore(context) }
    if (ShareIntent.isShare(intent)) {
      val fromHistory = (intent?.flags ?: 0) and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0
      if (fresh && !fromHistory) runCatching { capture(context, intent) }
      ShareIntent.clear(intent)
    }
  }

  /** Shares staged before a process death are still on disk; queue them again. */
  private fun restore(context: Context) {
    val app = context.applicationContext
    executor.execute {
      val root = File(app.cacheDir, DIRECTORY)
      synchronized(this) { inbox = root }
      sweepStale(root)
      val found = root.listFiles().orEmpty().sortedBy { it.lastModified() }.mapNotNull { directory ->
        val known = synchronized(this) { queue.any { it.token == directory.name } }
        if (known || !tokenPattern.matches(directory.name)) return@mapNotNull null
        runCatching { stagedShareFromJson(JSONObject(File(directory, METADATA).readText()), directory) }.getOrNull()
      }
      if (found.isEmpty()) return@execute
      // All of them: the cap applies to new arrivals, where it is reported.
      synchronized(this) {
        found.forEach {
          queue.addLast(it)
          if (File(File(root, it.token), CLAIMED).isFile) handedOver.add(it.token)
        }
      }
      synchronized(this) { listener }?.invoke()
    }
  }

  /** Test hook: wait for staging and restore work queued so far. */
  internal fun awaitIdle() {
    executor.submit {}.get()
  }

  /** Test hook: a new process has not restored yet. */
  internal fun resetForTest() {
    restored.set(false)
    synchronized(this) {
      queue.clear()
      handedOver.clear()
      inbox = null
    }
  }

  fun setListener(value: (() -> Unit)?) {
    val notify = synchronized(this) {
      listener = value
      value != null && queue.isNotEmpty()
    }
    if (notify) value?.invoke()
  }

  fun stage(context: Context, parsed: ParsedShare): StagedShare {
    val root = File(context.cacheDir, DIRECTORY)
    synchronized(this) { inbox = root }
    sweepStale(root)
    val token = UUID.randomUUID().toString()
    val directory = File(root, token)
    val files = ArrayList<StagedFile>()
    val rejected = ArrayList<RejectedFile>()
    parsed.refused.forEach { rejected.add(RejectedFile(it, "readFailed")) }
    var used = 0L
    val writable = directory.mkdirs() || directory.isDirectory
    if (!writable) {
      parsed.uris.forEach { rejected.add(RejectedFile(ShareIntent.fileName(null, it), "readFailed")) }
      return StagedShare(token, parsed.subject, parsed.text, parsed.to, parsed.cc, parsed.bcc, emptyList(), rejected, parsed.omitted)
    }
    val singleStream = parsed.uris.size == 1
    parsed.uris.forEachIndexed { index, uri ->
      val resolver = context.contentResolver
      val (displayName, declaredSize) = query(context, uri)
      val mime = ShareIntent.mimeType(
        runCatching { resolver.getType(uri) }.getOrNull(),
        if (singleStream) parsed.intentType else null,
        displayName ?: "",
      )
      val name = ShareIntent.fileName(displayName, uri, mime)
      if (declaredSize > ShareLimits.MAX_FILE_BYTES) {
        rejected.add(RejectedFile(name, "tooLarge"))
        return@forEachIndexed
      }
      val target = File(directory, index.toString())
      val budget = minOf(ShareLimits.MAX_FILE_BYTES, ShareLimits.MAX_TOTAL_BYTES - used)
      try {
        val size = copyBounded(context, uri, target, budget)
        if (size < 0) {
          target.delete()
          rejected.add(
            if (budget < ShareLimits.MAX_FILE_BYTES) RejectedFile(name, "totalExceeded", used)
            else RejectedFile(name, "tooLarge"),
          )
        } else {
          used += size
          files.add(StagedFile(target.absolutePath, name, mime, size))
        }
      } catch (_: Exception) {
        // Providers throw anything (IO, security, illegal state): one bad stream must not drop the rest.
        target.delete()
        rejected.add(RejectedFile(name, "readFailed"))
      }
    }
    val staged = StagedShare(token, parsed.subject, parsed.text, parsed.to, parsed.cc, parsed.bcc, files, rejected, parsed.omitted)
    persist(directory, staged)
    return staged
  }

  /** Metadata next to the copies, so a process death before the handover loses nothing. */
  private fun persist(directory: File, staged: StagedShare) {
    runCatching {
      val temporary = File(directory, "$METADATA.tmp")
      temporary.writeText(staged.toJson().toString())
      if (!temporary.renameTo(File(directory, METADATA))) temporary.delete()
    }
  }

  /** Bytes copied, or -1 when the stream is longer than [limit]. The declared size is not trusted. */
  private fun copyBounded(context: Context, uri: Uri, target: File, limit: Long): Long {
    val input = context.contentResolver.openInputStream(uri) ?: throw IOException("no stream")
    input.use { source ->
      target.outputStream().use { sink ->
        val buffer = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
          val read = source.read(buffer)
          if (read < 0) return total
          total += read
          if (total > limit) return -1
          sink.write(buffer, 0, read)
        }
      }
    }
  }

  private fun query(context: Context, uri: Uri): Pair<String?, Long> = runCatching {
    context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE), null, null, null)?.use { cursor ->
      if (!cursor.moveToFirst()) return@use null to -1L
      val nameIndex = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
      val sizeIndex = cursor.getColumnIndex(OpenableColumns.SIZE)
      val name = if (nameIndex >= 0 && !cursor.isNull(nameIndex)) cursor.getString(nameIndex) else null
      val size = if (sizeIndex >= 0 && !cursor.isNull(sizeIndex)) cursor.getLong(sizeIndex) else -1L
      name to size
    }
  }.getOrNull() ?: (null to -1L)

  private fun deleteStaged(context: Context, token: String) {
    if (!tokenPattern.matches(token)) return
    File(File(context.applicationContext.cacheDir, DIRECTORY), token).deleteRecursively()
  }

  /** Leftovers of an interrupted staging. A published share waits for its acknowledgement. */
  private fun sweepStale(root: File) {
    val cutoff = System.currentTimeMillis() - STALE_AFTER_MS
    val queued = synchronized(this) { queue.map { it.token }.toSet() }
    root.listFiles()?.forEach {
      if (it.lastModified() < cutoff && it.name !in queued && !File(it, METADATA).exists()) it.deleteRecursively()
    }
  }
}
