package de.tbuck.satchel.background

import android.Manifest
import android.app.AlarmManager
import android.content.Context
import android.content.Intent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowAlarmManager

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [31])
class CalendarExactAlarmTest {
  private val context: Context = RuntimeEnvironment.getApplication()
  private val alarms = shadowOf(context.getSystemService(AlarmManager::class.java))

  /** AlarmManager's window of an exact alarm; inexact ones carry another. */
  private fun windows() = alarms.scheduledAlarms.map { it.windowLengthMs }

  @Test fun aGrantTurnsInexactRemindersIntoExactOnes() {
    shadowOf(RuntimeEnvironment.getApplication()).grantPermissions(Manifest.permission.POST_NOTIFICATIONS)
    ShadowAlarmManager.setCanScheduleExactAlarms(false)
    val at = System.currentTimeMillis() + 60 * 60 * 1000L
    CalendarReminders.replace(context, listOf(CalendarReminder("a", at, "Standup", "", "event", "")), emptySet())
    assertFalse(CalendarReminders.exactAlarms(context))
    assertEquals(1, windows().size)
    assertTrue(windows().single() != 0L)

    ShadowAlarmManager.setCanScheduleExactAlarms(true)
    BootRescheduleReceiver().onReceive(
      context,
      Intent(AlarmManager.ACTION_SCHEDULE_EXACT_ALARM_PERMISSION_STATE_CHANGED),
    )
    assertEquals(listOf(0L), windows())
  }
}
