package de.tbuck.satchel.background

import android.Manifest
import android.app.AlarmManager
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import de.tbuck.satchel.MainActivity
import de.tbuck.satchel.R
import org.json.JSONArray
import org.json.JSONObject

/** One calendar reminder; [fireAtMs] is zero for one posted right away. */
data class CalendarReminder(
  val id: String,
  val fireAtMs: Long,
  val title: String,
  val body: String,
  val eventId: String,
  val startsAt: String,
)

/** What replacing the pending set does, and when an alarm still counts; pure, for the unit test. */
object CalendarReminderPlan {
  /** A reminder this late is dropped instead of shown, as the app itself does. */
  const val STALE_MS = 24 * 60 * 60 * 1000L

  data class Change(
    val cancel: List<CalendarReminder>,
    val schedule: List<CalendarReminder>,
    /** The current plan: an alarm for anything else is ignored. */
    val stored: List<CalendarReminder>,
  )

  /**
   * [keep] names passed firings that still exist, so their late alarms stay. A wanted one whose
   * time passed without ever being held is left out: the app posts it itself.
   */
  fun replace(
    held: List<CalendarReminder>,
    wanted: List<CalendarReminder>,
    keep: Set<String>,
    now: Long,
  ): Change {
    val heldIds = held.mapTo(HashSet()) { it.id }
    val schedule = wanted.filter { it.fireAtMs > now || it.id in heldIds }
    val scheduled = schedule.mapTo(HashSet()) { it.id }
    val late = held.filter { it.id !in scheduled && it.id in keep && now - it.fireAtMs < STALE_MS }
    val lateIds = late.mapTo(HashSet()) { it.id }
    return Change(
      cancel = held.filter { it.id !in scheduled && it.id !in lateIds },
      schedule = schedule,
      stored = schedule + late,
    )
  }

  /** The reminder an alarm may still show: in the current plan, for the same moment. */
  fun current(held: List<CalendarReminder>, id: String, fireAtMs: Long): CalendarReminder? =
    held.firstOrNull { it.id == id && it.fireAtMs == fireAtMs }

  /** A firing the receiver could not show, and when. */
  data class Refusal(val id: String, val atMs: Long)

  /** Adds [id] to the refusals still worth reporting; older ones are the app's business no longer. */
  fun refuse(refusals: List<Refusal>, id: String, now: Long): List<Refusal> =
    recent(refusals, now).filter { it.id != id } + Refusal(id, now)

  fun recent(refusals: List<Refusal>, now: Long): List<Refusal> =
    refusals.filter { now - it.atMs < STALE_MS }
}

/** What a replacement leaves the app to know. */
data class Replaced(val accepted: List<String>, val refused: List<String>)

/**
 * Calendar reminders on Android: AlarmManager fires them while the app is not
 * running. The pending set is stored, because alarms do not survive a reboot.
 */
object CalendarReminders {
  const val CHANNEL_ID = "calendar_reminders"
  const val EXTRA_EVENT_ID = "satchel.calendarEventId"
  const val EXTRA_STARTS_AT = "satchel.calendarStartsAt"
  private const val EXTRA_REMINDER_ID = "satchel.calendarReminderId"
  private const val EXTRA_FIRE_AT = "satchel.calendarFireAtMs"
  private const val PREFERENCES = "satchel.calendar-reminders"
  private const val PENDING = "pending"
  private const val REFUSED = "refused"
  private const val TAG = "SatchelCalendarReminders"

  /** `granted`, or `denied`: Android does not say whether it was ever asked. */
  fun permission(context: Context): String {
    if (Build.VERSION.SDK_INT >= 33 &&
      ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
    ) return "denied"
    val manager = NotificationManagerCompat.from(context)
    if (!manager.areNotificationsEnabled() ||
      manager.getNotificationChannel(CHANNEL_ID)?.importance == NotificationManager.IMPORTANCE_NONE
    ) return "denied"
    return "granted"
  }

  /**
   * The ids now held (none, with nothing pending, when notifications are not
   * allowed) and the firings an alarm could not show, until the app has taken them over.
   */
  @Synchronized
  fun replace(context: Context, wanted: List<CalendarReminder>, keep: Set<String>): Replaced {
    ensureChannel(context)
    val allowed = permission(context) == "granted"
    val change = CalendarReminderPlan.replace(
      load(context),
      if (allowed) wanted else emptyList(),
      if (allowed) keep else emptySet(),
      System.currentTimeMillis(),
    )
    change.cancel.forEach { cancel(context, it.id) }
    save(context, change.stored)
    change.schedule.forEach { schedule(context, it) }
    val refused = CalendarReminderPlan.recent(loadRefusals(context), System.currentTimeMillis())
    saveRefusals(context, refused)
    return Replaced(change.stored.map { it.id }, refused.map { it.id })
  }

  /** Posts one right away; returns why not when Android would not show it. */
  @Synchronized
  fun showNow(context: Context, reminder: CalendarReminder): String? {
    cancel(context, reminder.id)
    save(context, load(context).filter { it.id != reminder.id })
    return post(context, reminder)
  }

  @Synchronized
  fun fire(context: Context, id: String, fireAtMs: Long) {
    val held = load(context)
    val reminder = CalendarReminderPlan.current(held, id, fireAtMs) ?: return
    save(context, held.filter { it.id != id })
    show(context, reminder)
  }

  /** Posts it, or keeps a refusal for the app: it must not count as shown by the system. */
  private fun show(context: Context, reminder: CalendarReminder) {
    val reason = runCatching { post(context, reminder) }
      .onFailure { Log.e(TAG, "Unable to show a calendar reminder", it) }
      .getOrDefault("failed")
    if (reason != null) {
      saveRefusals(
        context,
        CalendarReminderPlan.refuse(loadRefusals(context), reminder.id, System.currentTimeMillis()),
      )
    }
  }

  /** False only on 12/12L with the permission off, or where a vendor revokes it. */
  fun exactAlarms(context: Context): Boolean =
    Build.VERSION.SDK_INT < Build.VERSION_CODES.S ||
      context.getSystemService(AlarmManager::class.java).canScheduleExactAlarms()

  /** After a reboot, an update or an exact-alarm grant: set the alarms again, show the ones missed. */
  @Synchronized
  fun restore(context: Context) {
    val now = System.currentTimeMillis()
    val (future, passed) = load(context).partition { it.fireAtMs > now }
    save(context, future)
    future.forEach { schedule(context, it) }
    passed.filter { now - it.fireAtMs < CalendarReminderPlan.STALE_MS }.forEach { show(context, it) }
  }

  private fun ensureChannel(context: Context) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
      context.getSystemService(NotificationManager::class.java).createNotificationChannel(
        NotificationChannel(
          CHANNEL_ID,
          NativeUiStrings.get(context, NativeUiStrings.CALENDAR_CHANNEL_NAME),
          NotificationManager.IMPORTANCE_HIGH,
        ),
      )
    }
  }

  private fun alarmIntent(context: Context, id: String, fireAtMs: Long = 0): PendingIntent = PendingIntent.getBroadcast(
    context,
    0,
    Intent(context, CalendarReminderReceiver::class.java).apply {
      // The data URI is what keeps one reminder's PendingIntent apart from another's.
      data = Uri.Builder().scheme("satchel-calendar").authority("alarm").appendPath(id).build()
      putExtra(EXTRA_REMINDER_ID, id)
      putExtra(EXTRA_FIRE_AT, fireAtMs)
    },
    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
  )

  private fun schedule(context: Context, reminder: CalendarReminder) {
    val alarms = context.getSystemService(AlarmManager::class.java)
    val intent = alarmIntent(context, reminder.id, reminder.fireAtMs)
    // Without exact alarms the system may deliver a few minutes late.
    try {
      if (exactAlarms(context)) {
        alarms.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, reminder.fireAtMs, intent)
        return
      }
    } catch (error: SecurityException) {
      Log.w(TAG, "Exact alarm refused", error)
    }
    alarms.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, reminder.fireAtMs, intent)
  }

  private fun cancel(context: Context, id: String) {
    context.getSystemService(AlarmManager::class.java).cancel(alarmIntent(context, id))
  }

  private fun post(context: Context, reminder: CalendarReminder): String? {
    ensureChannel(context)
    if (permission(context) != "granted") return SatchelNotifications.REASON_PERMISSION_DENIED
    val open = Intent(context, MainActivity::class.java).apply {
      flags = Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP
      data = Uri.Builder().scheme("satchel-calendar").authority("open").appendPath(reminder.id).build()
      putExtra(EXTRA_EVENT_ID, reminder.eventId)
      putExtra(EXTRA_STARTS_AT, reminder.startsAt)
    }
    val notification = NotificationCompat.Builder(context, CHANNEL_ID)
      .setSmallIcon(R.drawable.ic_notification)
      .setContentTitle(reminder.title)
      .setContentText(reminder.body)
      .setContentIntent(
        PendingIntent.getActivity(context, 0, open, PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE),
      )
      .setAutoCancel(true)
      .setCategory(NotificationCompat.CATEGORY_EVENT)
      .setPriority(NotificationCompat.PRIORITY_HIGH)
      .build()
    NotificationManagerCompat.from(context).notify(reminder.id, 0, notification)
    return null
  }

  private fun load(context: Context): List<CalendarReminder> = runCatching {
    val array = JSONArray(
      context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE).getString(PENDING, "[]"),
    )
    (0 until array.length()).map { index ->
      val item = array.getJSONObject(index)
      CalendarReminder(
        item.getString("id"),
        item.getLong("fireAtMs"),
        item.getString("title"),
        item.getString("body"),
        item.getString("eventId"),
        item.getString("startsAt"),
      )
    }
  }.getOrDefault(emptyList())

  private fun save(context: Context, reminders: List<CalendarReminder>) {
    val array = JSONArray()
    reminders.forEach {
      array.put(
        JSONObject()
          .put("id", it.id)
          .put("fireAtMs", it.fireAtMs)
          .put("title", it.title)
          .put("body", it.body)
          .put("eventId", it.eventId)
          .put("startsAt", it.startsAt),
      )
    }
    context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
      .edit()
      .putString(PENDING, array.toString())
      .commit()
  }

  private fun loadRefusals(context: Context): List<CalendarReminderPlan.Refusal> = runCatching {
    val array = JSONArray(
      context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE).getString(REFUSED, "[]"),
    )
    (0 until array.length()).map { index ->
      val item = array.getJSONObject(index)
      CalendarReminderPlan.Refusal(item.getString("id"), item.getLong("atMs"))
    }
  }.getOrDefault(emptyList())

  private fun saveRefusals(context: Context, refusals: List<CalendarReminderPlan.Refusal>) {
    val array = JSONArray()
    refusals.forEach { array.put(JSONObject().put("id", it.id).put("atMs", it.atMs)) }
    context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
      .edit()
      .putString(REFUSED, array.toString())
      .commit()
  }

  internal fun reminderId(intent: Intent): String? = intent.getStringExtra(EXTRA_REMINDER_ID)

  internal fun fireAtMs(intent: Intent): Long = intent.getLongExtra(EXTRA_FIRE_AT, 0)
}

class CalendarReminderReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val id = CalendarReminders.reminderId(intent) ?: return
    runCatching { CalendarReminders.fire(context, id, CalendarReminders.fireAtMs(intent)) }
      .onFailure { Log.e("SatchelCalendarReminders", "Unable to handle a calendar alarm", it) }
  }
}
