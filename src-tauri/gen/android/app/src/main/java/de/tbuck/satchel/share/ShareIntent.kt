package de.tbuck.satchel.share

import android.content.Intent
import android.net.Uri
import android.webkit.MimeTypeMap
import androidx.core.content.IntentCompat

/** Mirrors `src/utils/attachmentLimits.ts`; the composer enforces the same numbers. */
object ShareLimits {
  const val MAX_FILE_BYTES = 25_000_000L
  const val MAX_TOTAL_BYTES = 20_000_000L
  const val MAX_URIS = 50
  const val MAX_TEXT_CHARS = 200_000
  const val MAX_SUBJECT_CHARS = 998
  const val MAX_RECIPIENTS = 50
  const val MAX_NAME_CHARS = 120
}

/** What an ACTION_SEND / ACTION_SEND_MULTIPLE intent carries, before any file is read. */
data class ParsedShare(
  val subject: String?,
  val text: String?,
  val to: List<String>,
  val cc: List<String>,
  val bcc: List<String>,
  val uris: List<Uri>,
  /** Names of streams that were not `content://` and so were never opened. */
  val refused: List<String>,
  /** Streams beyond [ShareLimits.MAX_URIS] that were not looked at. */
  val omitted: Int = 0,
  val intentType: String?,
)

object ShareIntent {
  fun isShare(intent: Intent?): Boolean =
    intent?.action == Intent.ACTION_SEND || intent?.action == Intent.ACTION_SEND_MULTIPLE

  /**
   * Only `content://` streams are opened: a `file://` URI from another app
   * would let it point Satchel at the app's own private files. Satchel's own
   * FileProvider is refused for the same reason.
   */
  fun parse(intent: Intent?, ownAuthority: String): ParsedShare? {
    if (intent == null || !isShare(intent)) return null
    val streams = LinkedHashSet<Uri>()
    if (intent.action == Intent.ACTION_SEND) {
      IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let(streams::add)
    } else {
      IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let(streams::addAll)
    }
    if (streams.isEmpty()) {
      // Some senders only fill ClipData.
      val clip = intent.clipData
      if (clip != null) for (i in 0 until clip.itemCount) clip.getItemAt(i).uri?.let(streams::add)
    }
    val uris = ArrayList<Uri>()
    val refused = ArrayList<String>()
    var omitted = 0
    for (uri in streams) {
      if (uris.size >= ShareLimits.MAX_URIS) {
        omitted++
        continue
      }
      if (uri.scheme == "content" && !isOwnAuthority(uri.authority, ownAuthority)) {
        uris.add(uri)
      } else {
        refused.add(fileName(null, uri))
      }
    }
    val text = sharedText(intent)?.take(ShareLimits.MAX_TEXT_CHARS)?.takeIf { it.isNotBlank() }
    val subject = intent.getStringExtra(Intent.EXTRA_SUBJECT)
      ?.replace(Regex("[\\r\\n]+"), " ")?.trim()?.take(ShareLimits.MAX_SUBJECT_CHARS)?.takeIf { it.isNotEmpty() }
    val to = addresses(intent.getStringArrayExtra(Intent.EXTRA_EMAIL))
    val cc = addresses(intent.getStringArrayExtra(Intent.EXTRA_CC))
    val bcc = addresses(intent.getStringArrayExtra(Intent.EXTRA_BCC))
    if (text == null && subject == null && uris.isEmpty() && refused.isEmpty() && to.isEmpty()) return null
    return ParsedShare(subject, text, to, cc, bcc, uris, refused, omitted, intent.type)
  }

  /**
   * Android resolves `userId@authority` to the same provider, so the raw
   * authority must not be what is compared. An empty authority is refused too.
   */
  fun isOwnAuthority(authority: String?, own: String): Boolean {
    if (authority.isNullOrEmpty()) return true
    return authority.substringAfterLast('@').equals(own, ignoreCase = true)
  }

  /** EXTRA_TEXT as one string, or as a list (ACTION_SEND_MULTIPLE) joined in order; ClipData text last. */
  private fun sharedText(intent: Intent): String? {
    val single = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
    if (single != null) return single
    val items = intent.getCharSequenceArrayListExtra(Intent.EXTRA_TEXT)?.map { it.toString() }
      ?: intent.clipData?.let { clip -> (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).text?.toString() } }
    return items?.filter { it.isNotBlank() }?.joinToString("\n")
  }

  /** Drops the payload so a re-delivered or recreated Activity cannot share it twice. */
  fun clear(intent: Intent?) {
    intent ?: return
    if (!isShare(intent)) return
    intent.action = Intent.ACTION_MAIN
    intent.removeExtra(Intent.EXTRA_STREAM)
    intent.removeExtra(Intent.EXTRA_TEXT)
    intent.removeExtra(Intent.EXTRA_SUBJECT)
    intent.removeExtra(Intent.EXTRA_EMAIL)
    intent.removeExtra(Intent.EXTRA_CC)
    intent.removeExtra(Intent.EXTRA_BCC)
    intent.clipData = null
  }

  private fun addresses(values: Array<String>?): List<String> =
    values.orEmpty().map { it.trim() }
      .filter { it.length in 3..320 && '@' in it && it.none { c -> c.isISOControl() || c == '<' || c == '>' } }
      .distinct().take(ShareLimits.MAX_RECIPIENTS)

  /** A display name that cannot carry a path: the name only travels as JSON, never as a path. */
  fun fileName(displayName: String?, uri: Uri, mime: String? = null): String {
    var name = (displayName ?: uri.lastPathSegment ?: "")
      .substringAfterLast('/').substringAfterLast('\\')
      .filterNot { it.isISOControl() }
      .trim().trimStart('.')
    if (name.isEmpty()) name = "attachment"
    if (name.length > ShareLimits.MAX_NAME_CHARS) {
      val dot = name.lastIndexOf('.')
      val extension = if (dot > 0 && name.length - dot <= 12) name.substring(dot) else ""
      name = name.take(ShareLimits.MAX_NAME_CHARS - extension.length) + extension
    }
    if ('.' !in name && mime != null) {
      MimeTypeMap.getSingleton().getExtensionFromMimeType(mime)?.let { name += ".$it" }
    }
    return name
  }

  private val mimePattern = Regex("^[a-z0-9][a-z0-9!#$&^_.+-]*/[a-z0-9][a-z0-9!#$&^_.+-]*$")

  /** The provider's type first, the intent's for a single stream next, the extension last. */
  fun mimeType(providerType: String?, intentType: String?, name: String): String {
    fun usable(value: String?): String? {
      val v = value?.substringBefore(';')?.trim()?.lowercase() ?: return null
      return v.takeIf { mimePattern.matches(it) && !it.endsWith("/*") && it != "application/octet-stream" }
    }
    usable(providerType)?.let { return it }
    usable(intentType)?.let { return it }
    val extension = name.substringAfterLast('.', "").lowercase()
    usable(MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension))?.let { return it }
    return "application/octet-stream"
  }
}
