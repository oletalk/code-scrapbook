package main

import (
	"fmt"
	"time"
)

type EventProcessor struct {
	noEvents     bool
	appointments int
	dispText     string
	isToday      bool
	eventInText  string
	tooltipDay   TooltipDetail
	activeAlarm  bool
}

func (ep *EventProcessor) init() {
	ep.noEvents = true
	ep.appointments = 0
	ep.activeAlarm = false
}

func (ep *EventProcessor) initDay() {
	// these below are probably unnecessary
	// ep.eventInText = ""
	ep.tooltipDay = TooltipDetail{}
}

// TODO: can't call this with an empty bunch of events btw
func (ep *EventProcessor) process(dayNum int, events []Event) {
	now := time.Now()
	dte := now.AddDate(0, 0, dayNum)
	dayofwk, _ := dayofweek_time(dte, now)
	ep.isToday = (dayofwk == "Today")
	ep.tooltipDay.heading(fmt.Sprintf("%s, %s", dayofwk, events[len(events)-1].StartDate))
	for _, event := range events {
		ep.noEvents = false
		hasAlarms := ""
		if len(event.Alarms) > 0 {
			// fmt.Printf(" CHECK: event has %d alarm(s). \n", len(event.Alarms))
			for a := range event.Alarms {
				if checkAlarm(event.StartDate, event.StartTime, event.Alarms[a].Delta, now) {
					ep.activeAlarm = true
					hasAlarms = "🔔"
				}
			}
		}
		if event.AllDay != "True" {
			ep.appointments += 1
			// dispText := fmt.Sprintf("%s-%s %s", event.StartTime, event.EndTime, event.Title)
			dispText := fmt.Sprintf("%s %s %s %s", event.StartEndTimeStyle, event.Title, event.RepeatSymbol, hasAlarms)
			if ep.isToday && ep.eventInText == "" {
				ep.eventInText = dispText
			}
			ep.tooltipDay.add_entry(dispText)
		} else {
			// dispText := fmt.Sprintf("%s (All Day)", event.Title)
			dispText := fmt.Sprintf("%s %s %s %s", event.StartEndTimeStyle, event.Title, event.RepeatSymbol, hasAlarms)
			if ep.isToday && ep.eventInText == "" {
				ep.eventInText = dispText
			}
			ep.tooltipDay.add_entry(dispText)
		}
	}
}

func getTime(givenDate string, givenTime string, now time.Time) (time.Time, error) {
	if givenTime == "" {
		givenTime = "00:00"
	}
	t, err := time.Parse("2006-01-02T15:04", givenDate+"T"+givenTime)
	if err != nil {
		return now, err
	}
	retTime := time.Date(t.Year(), t.Month(), t.Day(), t.Hour(), t.Minute(), t.Second(), 0, now.Location())
	return retTime, nil
}

func checkAlarm(startDate string, startTime string, deltaSecs float32, now time.Time) bool {
	// only check alarms if event is today
	// fmt.Printf(" CHECK: alarm delta %f seconds for date and time '%s %s' ...\n", deltaSecs, startDate, startTime)
	t, err := getTime(startDate, startTime, now)
	if err == nil { // don't process if we have a problem with the time
		alarmTime := t
		duration := time.Duration(deltaSecs) * time.Second
		alarmTime = alarmTime.Add(duration)
		// fmt.Printf("alarm time = %s", alarmTime.String())
		if now.After(alarmTime) {
			// fmt.Println(" YES: alarm time passed ")
			if now.After(t) {
				// fmt.Println("BUT NO: event start time passed ")
				return false
			}
			return true
		} else {
			// fmt.Println(" NO: it's not the alarm time yet! ")
			return false
		}
	} else {
		// fmt.Println(" NO: error parsing start time ")
		return false
	}
}
