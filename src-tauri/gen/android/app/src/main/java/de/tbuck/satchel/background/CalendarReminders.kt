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

/** What replacing the pending set cancels and keeps; pure, for the unit test. */
object CalendarReminderPlan {
  /** A reminder this late is dropped instead of shown, as the app itself does. */
  const val STALE_MS = 24 * 60 * 60 * 1000L

  /** Pending alarms that are no longer wanted. A passed one has yet to fire. */
  fun cancelled(held: List<CalendarReminder>, wanted: List<CalendarReminder>, now: Long): List<CalendarReminder> {
    val ids = wanted.mapTo(HashSet()) { it.id }
    return held.filter { it.id !in ids && it.fireAtMs > now }
  }

  /** What stays stored: the wanted ones, and late ones still on their way. */
  fun stored(held: List<CalendarReminder>, wanted: List<CalendarReminder>, now: Long): List<CalendarReminder> {
    val ids = wanted.mapTo(HashSet()) { it.id }
    return wanted + held.filter { it.id !in ids && it.fireAtMs <= now && now - it.fireAtMs < STALE_MS }
  }
}

/**
 * Calendar reminders on Android: AlarmManager fires them while the app is not
 * running. The pending set is stored, because alarms do not survive a reboot.
 */
object CalendarReminders {
  const val CHANNEL_ID = "calendar_reminders"
  const val EXTRA_EVENT_ID = "satchel.calendarEventId"
  const val EXTRA_STARTS_AT = "satchel.calendarStartsAt"
  private const val EXTRA_REMINDER_ID = "satchel.calendarReminderId"
  private const val PREFERENCES = "satchel.calendar-reminders"
  private const val PENDING = "pending"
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

  /** Returns false, with nothing pending, when notifications are not allowed. */
  @Synchronized
  fun replace(context: Context, wanted: List<CalendarReminder>): Boolean {
    ensureChannel(context)
    val allowed = permission(context) == "granted"
    val next = if (allowed) wanted else emptyList()
    val now = System.currentTimeMillis()
    val held = load(context)
    CalendarReminderPlan.cancelled(held, next, now).forEach { cancel(context, it.id) }
    save(context, CalendarReminderPlan.stored(held, next, now))
    next.forEach { schedule(context, it) }
    return allowed
  }

  /** Posts one right away; returns why not when Android would not show it. */
  @Synchronized
  fun showNow(context: Context, reminder: CalendarReminder): String? {
    cancel(context, reminder.id)
    save(context, load(context).filter { it.id != reminder.id })
    return post(context, reminder)
  }

  @Synchronized
  fun fire(context: Context, id: String) {
    val held = load(context)
    val reminder = held.firstOrNull { it.id == id } ?: return
    save(context, held.filter { it.id != id })
    post(context, reminder)
  }

  /** After a reboot or an update: set the alarms again, show the ones missed. */
  @Synchronized
  fun restore(context: Context) {
    val now = System.currentTimeMillis()
    val (future, passed) = load(context).partition { it.fireAtMs > now }
    save(context, future)
    future.forEach { schedule(context, it) }
    passed.filter { now - it.fireAtMs < CalendarReminderPlan.STALE_MS }.forEach { post(context, it) }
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

  private fun alarmIntent(context: Context, id: String): PendingIntent = PendingIntent.getBroadcast(
    context,
    0,
    Intent(context, CalendarReminderReceiver::class.java).apply {
      // The data URI is what keeps one reminder's PendingIntent apart from another's.
      data = Uri.Builder().scheme("satchel-calendar").authority("alarm").appendPath(id).build()
      putExtra(EXTRA_REMINDER_ID, id)
    },
    PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
  )

  private fun schedule(context: Context, reminder: CalendarReminder) {
    val alarms = context.getSystemService(AlarmManager::class.java)
    val intent = alarmIntent(context, reminder.id)
    // Without the exact-alarm grant (off by default from Android 14) the
    // system may deliver a few minutes late.
    val exact = Build.VERSION.SDK_INT < Build.VERSION_CODES.S || alarms.canScheduleExactAlarms()
    try {
      if (exact) {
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

  internal fun reminderId(intent: Intent): String? = intent.getStringExtra(EXTRA_REMINDER_ID)
}

class CalendarReminderReceiver : BroadcastReceiver() {
  override fun onReceive(context: Context, intent: Intent) {
    val id = CalendarReminders.reminderId(intent) ?: return
    runCatching { CalendarReminders.fire(context, id) }
      .onFailure { Log.e("SatchelCalendarReminders", "Unable to show a calendar reminder", it) }
  }
}
