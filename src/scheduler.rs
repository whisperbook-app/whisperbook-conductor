//! Bounded local dispatch policy. This is not a worker lease/fence ledger.
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub job_id: String,
    pub wanted_key: String,
    pub priority: u64,
    pub placement_epoch: u64,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub job_id: String,
    pub wanted_key: String,
    pub placement_epoch: u64,
}
pub trait Executor {
    fn start(&mut self, job: &Job) -> Result<()>;
    fn cancel(&mut self, job_id: &str) -> Result<()>;
}
pub struct Scheduler {
    slots: usize,
    pending: BTreeMap<String, Job>,
    running: BTreeMap<String, Job>,
    paused: bool,
}
impl Scheduler {
    pub fn new(slots: usize) -> Result<Self> {
        if slots == 0 {
            return Err(Error::domain("invalid_slots", "at least one slot required"));
        }
        Ok(Self {
            slots,
            pending: BTreeMap::new(),
            running: BTreeMap::new(),
            paused: false,
        })
    }
    pub fn update(&mut self, jobs: Vec<Job>) {
        let mut next = BTreeMap::new();
        for job in jobs {
            if !self
                .running
                .values()
                .any(|r| r.wanted_key == job.wanted_key)
            {
                next.entry(job.job_id.clone())
                    .and_modify(|old: &mut Job| old.priority = old.priority.min(job.priority))
                    .or_insert(job);
            }
        }
        self.pending = next;
    }
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }
    pub fn running(&self) -> usize {
        self.running.len()
    }
    pub fn dispatch(&mut self, executor: &mut impl Executor) -> Result<Vec<Job>> {
        if self.paused {
            return Ok(vec![]);
        }
        let mut started = vec![];
        let mut keys = self
            .running
            .values()
            .map(|j| j.wanted_key.clone())
            .collect::<BTreeSet<_>>();
        while self.running.len() < self.slots {
            let job = self
                .pending
                .values()
                .filter(|j| !keys.contains(&j.wanted_key))
                .min_by_key(|j| (j.priority, j.job_id.clone()))
                .cloned();
            let Some(job) = job else {
                break;
            };
            executor.start(&job)?;
            self.pending.remove(&job.job_id);
            keys.insert(job.wanted_key.clone());
            self.running.insert(job.job_id.clone(), job.clone());
            started.push(job);
        }
        Ok(started)
    }
    /// An old completion only releases its own slot; book adoption is a separate command.
    pub fn complete(&mut self, completion: &Completion) -> bool {
        if self.running.get(&completion.job_id).is_some_and(|j| {
            j.wanted_key == completion.wanted_key && j.placement_epoch == completion.placement_epoch
        }) {
            self.running.remove(&completion.job_id);
            true
        } else {
            false
        }
    }
    pub fn cancel_obsolete(
        &mut self,
        wanted: &BTreeSet<String>,
        executor: &mut impl Executor,
    ) -> Result<()> {
        let obsolete = self
            .running
            .values()
            .filter(|j| !wanted.contains(&j.wanted_key))
            .map(|j| j.job_id.clone())
            .collect::<Vec<_>>();
        for id in obsolete {
            executor.cancel(&id)?;
            self.running.remove(&id);
        }
        Ok(())
    }
}
