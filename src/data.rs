use crate::{Aggregate, Date, Resolution, Time, policy::Policy};
use core::fmt;
use std::collections::BTreeMap;

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
// TODO: RLE the dates?
pub(crate) struct CompactedData<T> {
    pub historical: BTreeMap<Date, OneDay<T>>,
    pub today: Option<(Date, OneDay<T>)>,
}

#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub(crate) struct OneDay<T> {
    start: Time,          // also encodes the resolution
    data: Vec<Option<T>>, // dense in times after `start`
}

impl<T: Aggregate> OneDay<T> {
    fn set_resolution(&mut self, res: Resolution) {
        assert!(res <= self.resolution());
        let new_len = self.data.len() / (res / self.resolution()) as usize;
        eprintln!(
            "{} -> {res}, {} -> {new_len}",
            self.resolution(),
            self.data.len(),
        );
        let old = std::mem::replace(
            self,
            OneDay {
                start: self.start.with_res(res).unwrap(),
                data: Vec::with_capacity(new_len),
            },
        );
        for (t, x) in with_max_res(res, old.into_iter()) {
            self.push(t, x)
        }
    }
}

impl<T> OneDay<T> {
    fn resolution(&self) -> Resolution {
        self.start.resolution()
    }

    fn end(&self) -> Time {
        self.start.advance(self.data.len() as u32)
    }

    pub fn push(&mut self, time: Time, x: T) {
        while time > self.end() {
            self.data.push(None);
        }
        self.data.push(Some(x));
    }

    fn into_iter(self) -> impl Iterator<Item = (Time, T)> {
        self.data
            .into_iter()
            .enumerate()
            .map(move |(i, x)| (self.start.advance(i as u32), x))
            .filter_map(|(t, x)| Some((t, x?)))
    }

    fn iter(&self) -> impl Iterator<Item = (Time, &T)> {
        self.data
            .iter()
            .enumerate()
            .map(move |(i, x)| (self.start.advance(i as u32), x))
            .filter_map(|(t, x)| Some((t, x.as_ref()?)))
    }
}

impl<T> Default for CompactedData<T> {
    fn default() -> Self {
        Self {
            historical: Default::default(),
            today: Default::default(),
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for CompactedData<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut map = f.debug_map();
        for (date, xs) in &self.historical {
            for (i, x) in xs.data.iter().enumerate() {
                let time = xs.start.advance(i as u32);
                map.entry(&format_args!("{date} {time}"), x);
            }
        }
        if let Some((date, xs)) = &self.today {
            for (i, x) in xs.data.iter().enumerate() {
                let time = xs.start.advance(i as u32);
                map.entry(&format_args!("{date} {time}"), x);
            }
        }
        map.finish()
    }
}

impl<T> CompactedData<T> {
    pub fn is_empty(&self) -> bool {
        self.iter_days().all(|x| x.1.data.is_empty())
    }

    pub fn len(&self) -> usize {
        self.iter_days().map(|x| x.1.data.len()).sum::<usize>()
    }

    fn iter_days(&self) -> impl DoubleEndedIterator<Item = (Date, &OneDay<T>)> {
        self.historical
            .iter()
            .map(|x| (*x.0, x.1))
            .chain(self.today.as_ref().map(|x| (x.0, &x.1)))
    }

    /// Goes from old -> new
    pub fn iter(&self) -> impl Iterator<Item = (Date, Time, &T)> {
        self.iter_days()
            .flat_map(|(d, xs)| xs.iter().map(move |(t, x)| (d, t, x)))
    }
}

impl<T: Aggregate> CompactedData<T> {
    pub fn today(&mut self, policy: &Policy, date: Date, time: Time) -> &mut OneDay<T> {
        if self.today.as_ref().map(|x| x.0) == Some(date) {
            return self.today.as_mut().map(|x| &mut x.1).unwrap();
        }
        self.historical.extend(self.today.take());
        self.apply_policy(policy, date);
        &mut self
            .today
            .insert((
                date,
                OneDay {
                    start: time,
                    data: vec![],
                },
            ))
            .1
    }

    /// Remove data on days up to and including `up_to`
    fn discard(&mut self, up_to: Date) {
        self.historical.retain(|date, _| *date > up_to)
        // self.historical = self.historical.split_off(up_to + 1);
    }

    /// Compact data on days up to and including `up_to`, reducing the
    /// resolution to (at most) `res`
    fn compact(&mut self, up_to: Date, res: Resolution) {
        for (_, xs) in self.historical.range_mut(..=up_to) {
            xs.set_resolution(res);
        }
    }

    // TODO: The compactions could be combined... but it doesn't matter: this
    // isn't the fast path
    pub(crate) fn apply_policy(&mut self, policy: &Policy, date: Date) {
        let date = jiff::civil::date(date.year, date.month, date.day);

        // Remove data no longer covered by any policy
        let up_to = date - jiff::Span::new().days(policy.max_retention);
        let up_to = Date {
            year: up_to.year(),
            month: up_to.month(),
            day: up_to.day(),
        };
        self.discard(up_to);

        for (days, res) in &policy.compaction_rules {
            let up_to = date - jiff::Span::new().days(*days);
            let up_to = Date {
                year: up_to.year(),
                month: up_to.month(),
                day: up_to.day(),
            };
            self.compact(up_to, *res);
        }
    }
}

/// Assumes all items are for the same date
pub(crate) fn with_max_res<T: Aggregate>(
    res: Resolution,
    xs: impl Iterator<Item = (Time, T)>,
) -> impl Iterator<Item = (Time, T)> {
    let mut cur: Option<(Time, T)> = None;
    xs.map(Some).chain([None]).filter_map(move |x| match x {
        Some((mut time, x)) => {
            time.reduce_to(res);
            if let Some(cur) = &mut cur {
                if cur.0 == time {
                    cur.1.merge(x);
                    return None;
                }
            }
            cur.replace((time, x))
        }
        None => cur.take(),
    })
}
