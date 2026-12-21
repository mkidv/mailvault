// SPDX-License-Identifier: MIT

//! High-level non-mail MAPI item models: `MapiContact` (`IPM.Contact`),
//! `MapiAppointment` (`IPM.Appointment`), and `MapiTask` (`IPM.Task`).

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::ltp::{
    PT_BOOLEAN, PT_LONG, PT_MV_UNICODE, PT_SYSTIME, PT_UNICODE, RawProp, decode_mv_unicode,
    decode_prop_string, encode_mv_unicode, encode_utf16le,
};
use crate::mapi::props::*;
use crate::mapi::types::{MapiMessage, MapiRecipient};

/// High-level Outlook Contact (`IPM.Contact`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapiContact {
    pub display_name: String,
    pub given_name: Option<String>,
    pub surname: Option<String>,
    pub company_name: Option<String>,
    pub job_title: Option<String>,
    pub email: Option<String>,
    pub business_phone: Option<String>,
    pub mobile_phone: Option<String>,
    pub home_phone: Option<String>,
    pub notes: Option<String>,
    pub categories: Vec<String>,
}

impl MapiContact {
    /// Creates a new `IPM.Contact` with the given `display_name`.
    pub fn new(display_name: impl Into<String>) -> Self {
        Self {
            display_name: display_name.into(),
            ..Self::default()
        }
    }

    pub fn given_name(mut self, v: impl Into<String>) -> Self {
        self.given_name = Some(v.into());
        self
    }

    pub fn surname(mut self, v: impl Into<String>) -> Self {
        self.surname = Some(v.into());
        self
    }

    pub fn company(mut self, v: impl Into<String>) -> Self {
        self.company_name = Some(v.into());
        self
    }

    pub fn job_title(mut self, v: impl Into<String>) -> Self {
        self.job_title = Some(v.into());
        self
    }

    pub fn email(mut self, v: impl Into<String>) -> Self {
        self.email = Some(v.into());
        self
    }

    pub fn business_phone(mut self, v: impl Into<String>) -> Self {
        self.business_phone = Some(v.into());
        self
    }

    pub fn mobile_phone(mut self, v: impl Into<String>) -> Self {
        self.mobile_phone = Some(v.into());
        self
    }

    pub fn home_phone(mut self, v: impl Into<String>) -> Self {
        self.home_phone = Some(v.into());
        self
    }

    pub fn notes(mut self, v: impl Into<String>) -> Self {
        self.notes = Some(v.into());
        self
    }

    pub fn category(mut self, cat: impl Into<String>) -> Self {
        self.categories.push(cat.into());
        self
    }

    /// Converts this contact into a `MapiMessage` (`message_class = "IPM.Contact"`).
    pub fn to_message(&self) -> MapiMessage {
        let mut msg = MapiMessage {
            message_class: String::from("IPM.Contact"),
            subject: self.display_name.clone(),
            body_plain: self.notes.clone(),
            ..MapiMessage::default()
        };
        set_opt_str(&mut msg, PR_DISPLAY_NAME, Some(&self.display_name));
        set_opt_str(&mut msg, PR_GIVEN_NAME, self.given_name.as_deref());
        set_opt_str(&mut msg, PR_SURNAME, self.surname.as_deref());
        set_opt_str(&mut msg, PR_COMPANY_NAME, self.company_name.as_deref());
        set_opt_str(&mut msg, PR_TITLE, self.job_title.as_deref());
        set_opt_str(&mut msg, PR_EMAIL_ADDRESS, self.email.as_deref());
        set_opt_str(
            &mut msg,
            PR_BUSINESS_TELEPHONE_NUMBER,
            self.business_phone.as_deref(),
        );
        set_opt_str(
            &mut msg,
            PR_MOBILE_TELEPHONE_NUMBER,
            self.mobile_phone.as_deref(),
        );
        set_opt_str(
            &mut msg,
            PR_HOME_TELEPHONE_NUMBER,
            self.home_phone.as_deref(),
        );
        if !self.categories.is_empty() {
            msg.extra_props.insert(
                PR_KEYWORDS_MV,
                RawProp {
                    prop_type: PT_MV_UNICODE,
                    data: encode_mv_unicode(&self.categories),
                },
            );
        }
        msg
    }

    /// Parses a `MapiContact` from a `MapiMessage` if `message_class` starts with `"IPM.Contact"`.
    pub fn from_message(msg: &MapiMessage) -> Option<Self> {
        if !msg.message_class.starts_with("IPM.Contact") {
            return None;
        }
        Some(Self {
            display_name: get_extra_str(msg, PR_DISPLAY_NAME)
                .unwrap_or_else(|| msg.subject.clone()),
            given_name: get_extra_str(msg, PR_GIVEN_NAME),
            surname: get_extra_str(msg, PR_SURNAME),
            company_name: get_extra_str(msg, PR_COMPANY_NAME),
            job_title: get_extra_str(msg, PR_TITLE),
            email: get_extra_str(msg, PR_EMAIL_ADDRESS),
            business_phone: get_extra_str(msg, PR_BUSINESS_TELEPHONE_NUMBER),
            mobile_phone: get_extra_str(msg, PR_MOBILE_TELEPHONE_NUMBER),
            home_phone: get_extra_str(msg, PR_HOME_TELEPHONE_NUMBER),
            notes: msg.body_plain.clone(),
            categories: get_extra_mv(msg, PR_KEYWORDS_MV),
        })
    }
}

/// High-level Outlook Calendar Appointment / Meeting (`IPM.Appointment`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapiAppointment {
    pub subject: String,
    pub location: Option<String>,
    /// Start timestamp (Unix seconds UTC).
    pub start_time: i64,
    /// End timestamp (Unix seconds UTC).
    pub end_time: i64,
    pub all_day: bool,
    pub organizer_name: Option<String>,
    pub organizer_email: Option<String>,
    pub attendees: Vec<MapiRecipient>,
    pub body_plain: Option<String>,
    pub categories: Vec<String>,
}

impl MapiAppointment {
    /// Creates a new `IPM.Appointment` with the given `subject`.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }

    pub fn location(mut self, v: impl Into<String>) -> Self {
        self.location = Some(v.into());
        self
    }

    pub fn start(mut self, dt: time::OffsetDateTime) -> Self {
        self.start_time = dt.unix_timestamp();
        self
    }

    pub fn end(mut self, dt: time::OffsetDateTime) -> Self {
        self.end_time = dt.unix_timestamp();
        self
    }

    pub fn all_day(mut self, v: bool) -> Self {
        self.all_day = v;
        self
    }

    pub fn organizer(mut self, name: impl Into<String>, email: impl Into<String>) -> Self {
        self.organizer_name = Some(name.into());
        self.organizer_email = Some(email.into());
        self
    }

    pub fn attendee(mut self, name: impl Into<String>, email: impl Into<String>) -> Self {
        self.attendees.push(MapiRecipient::to(name, email));
        self
    }

    pub fn body_plain(mut self, v: impl Into<String>) -> Self {
        self.body_plain = Some(v.into());
        self
    }

    pub fn category(mut self, cat: impl Into<String>) -> Self {
        self.categories.push(cat.into());
        self
    }

    /// Converts this appointment into a `MapiMessage` (`message_class = "IPM.Appointment"`).
    pub fn to_message(&self) -> MapiMessage {
        let mut msg = MapiMessage {
            message_class: String::from("IPM.Appointment"),
            subject: self.subject.clone(),
            body_plain: self.body_plain.clone(),
            sender_name: self.organizer_name.clone(),
            sender_email: self.organizer_email.clone(),
            recipients: self.attendees.clone(),
            delivery_time: Some(self.start_time),
            submit_time: Some(self.start_time),
            ..MapiMessage::default()
        };
        set_opt_str(&mut msg, PR_LOCATION, self.location.as_deref());
        msg.extra_props.insert(
            PR_START_DATE,
            RawProp {
                prop_type: PT_SYSTIME,
                data: unix_secs_to_filetime(self.start_time)
                    .to_le_bytes()
                    .to_vec(),
            },
        );
        msg.extra_props.insert(
            PR_END_DATE,
            RawProp {
                prop_type: PT_SYSTIME,
                data: unix_secs_to_filetime(self.end_time).to_le_bytes().to_vec(),
            },
        );
        msg.extra_props.insert(
            PR_APPT_ALL_DAY,
            RawProp {
                prop_type: PT_BOOLEAN,
                data: vec![u8::from(self.all_day)],
            },
        );
        if !self.categories.is_empty() {
            msg.extra_props.insert(
                PR_KEYWORDS_MV,
                RawProp {
                    prop_type: PT_MV_UNICODE,
                    data: encode_mv_unicode(&self.categories),
                },
            );
        }
        msg
    }

    /// Parses a `MapiAppointment` from a `MapiMessage` if `message_class` starts with `"IPM.Appointment"`.
    pub fn from_message(msg: &MapiMessage) -> Option<Self> {
        if !msg.message_class.starts_with("IPM.Appointment") {
            return None;
        }
        Some(Self {
            subject: msg.subject.clone(),
            location: get_extra_str(msg, PR_LOCATION),
            start_time: get_extra_filetime(msg, PR_START_DATE)
                .or(msg.delivery_time)
                .unwrap_or(0),
            end_time: get_extra_filetime(msg, PR_END_DATE)
                .or(msg.delivery_time)
                .unwrap_or(0),
            all_day: get_extra_bool(msg, PR_APPT_ALL_DAY).unwrap_or(false),
            organizer_name: msg.sender_name.clone(),
            organizer_email: msg.sender_email.clone(),
            attendees: msg.recipients.clone(),
            body_plain: msg.body_plain.clone(),
            categories: get_extra_mv(msg, PR_KEYWORDS_MV),
        })
    }
}

/// High-level Outlook Task (`IPM.Task`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MapiTask {
    pub subject: String,
    pub start_time: Option<i64>,
    pub due_time: Option<i64>,
    pub completed: bool,
    pub percent_complete: u8,
    pub importance: u32,
    pub body_plain: Option<String>,
    pub categories: Vec<String>,
}

impl MapiTask {
    /// Creates a new `IPM.Task` with the given `subject`.
    pub fn new(subject: impl Into<String>) -> Self {
        Self {
            subject: subject.into(),
            ..Self::default()
        }
    }

    pub fn start(mut self, dt: time::OffsetDateTime) -> Self {
        self.start_time = Some(dt.unix_timestamp());
        self
    }

    pub fn due(mut self, dt: time::OffsetDateTime) -> Self {
        self.due_time = Some(dt.unix_timestamp());
        self
    }

    pub fn completed(mut self, v: bool) -> Self {
        self.completed = v;
        self
    }

    pub fn percent_complete(mut self, pct: u8) -> Self {
        self.percent_complete = pct.min(100);
        self
    }

    pub fn importance(mut self, imp: u32) -> Self {
        self.importance = imp;
        self
    }

    pub fn body_plain(mut self, v: impl Into<String>) -> Self {
        self.body_plain = Some(v.into());
        self
    }

    pub fn category(mut self, cat: impl Into<String>) -> Self {
        self.categories.push(cat.into());
        self
    }

    /// Converts this task into a `MapiMessage` (`message_class = "IPM.Task"`).
    pub fn to_message(&self) -> MapiMessage {
        let mut msg = MapiMessage {
            message_class: String::from("IPM.Task"),
            subject: self.subject.clone(),
            body_plain: self.body_plain.clone(),
            importance: self.importance,
            delivery_time: self.due_time.or(self.start_time),
            submit_time: self.start_time.or(self.due_time),
            ..MapiMessage::default()
        };
        if let Some(st) = self.start_time {
            msg.extra_props.insert(
                PR_START_DATE,
                RawProp {
                    prop_type: PT_SYSTIME,
                    data: unix_secs_to_filetime(st).to_le_bytes().to_vec(),
                },
            );
        }
        if let Some(dt) = self.due_time {
            msg.extra_props.insert(
                PR_END_DATE,
                RawProp {
                    prop_type: PT_SYSTIME,
                    data: unix_secs_to_filetime(dt).to_le_bytes().to_vec(),
                },
            );
        }
        msg.extra_props.insert(
            PR_TASK_COMPLETE,
            RawProp {
                prop_type: PT_BOOLEAN,
                data: vec![u8::from(self.completed)],
            },
        );
        msg.extra_props.insert(
            PR_TASK_PERCENT,
            RawProp {
                prop_type: PT_LONG,
                data: (self.percent_complete.min(100) as u32)
                    .to_le_bytes()
                    .to_vec(),
            },
        );
        if !self.categories.is_empty() {
            msg.extra_props.insert(
                PR_KEYWORDS_MV,
                RawProp {
                    prop_type: PT_MV_UNICODE,
                    data: encode_mv_unicode(&self.categories),
                },
            );
        }
        msg
    }

    /// Parses a `MapiTask` from a `MapiMessage` if `message_class` starts with `"IPM.Task"`.
    pub fn from_message(msg: &MapiMessage) -> Option<Self> {
        if !msg.message_class.starts_with("IPM.Task") {
            return None;
        }
        Some(Self {
            subject: msg.subject.clone(),
            start_time: get_extra_filetime(msg, PR_START_DATE),
            due_time: get_extra_filetime(msg, PR_END_DATE),
            completed: get_extra_bool(msg, PR_TASK_COMPLETE).unwrap_or(false),
            percent_complete: get_extra_u32(msg, PR_TASK_PERCENT)
                .map(|v| v.min(100) as u8)
                .unwrap_or(0),
            importance: msg.importance,
            body_plain: msg.body_plain.clone(),
            categories: get_extra_mv(msg, PR_KEYWORDS_MV),
        })
    }
}

fn set_opt_str(msg: &mut MapiMessage, prop_id: u16, val: Option<&str>) {
    if let Some(s) = val {
        msg.extra_props.insert(
            prop_id,
            RawProp {
                prop_type: PT_UNICODE,
                data: encode_utf16le(s),
            },
        );
    }
}

fn get_extra_str(msg: &MapiMessage, prop_id: u16) -> Option<String> {
    let p = msg.extra_props.get(&prop_id)?;
    decode_prop_string(p.prop_type, &p.data)
}

fn get_extra_filetime(msg: &MapiMessage, prop_id: u16) -> Option<i64> {
    let p = msg.extra_props.get(&prop_id)?;
    if p.data.len() >= 8 {
        let ft = u64::from_le_bytes(p.data[0..8].try_into().unwrap());
        Some(filetime_to_unix_secs(ft))
    } else {
        None
    }
}

fn get_extra_bool(msg: &MapiMessage, prop_id: u16) -> Option<bool> {
    let p = msg.extra_props.get(&prop_id)?;
    p.data.first().map(|&b| b != 0)
}

fn get_extra_u32(msg: &MapiMessage, prop_id: u16) -> Option<u32> {
    let p = msg.extra_props.get(&prop_id)?;
    if p.data.len() >= 4 {
        Some(u32::from_le_bytes(p.data[0..4].try_into().unwrap()))
    } else {
        None
    }
}

fn get_extra_mv(msg: &MapiMessage, prop_id: u16) -> Vec<String> {
    msg.extra_props
        .get(&prop_id)
        .map(|p| decode_mv_unicode(&p.data))
        .unwrap_or_default()
}
