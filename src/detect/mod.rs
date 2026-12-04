//! Detection rules for leftovers that survive restores. Each rule prints what it finds
//! and adds the fixes to a repack plan. Add a rule: new module + `Rule` variant.

use anyhow::Result;
use clap::ValueEnum;
use crabapple::Backup;

use crate::repack::Plan;

mod mybloxx;

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Rule {
    /// MYbloXX ad blocker: PAC proxy, supervision flag, tweak prefs.
    #[value(alias = "myxxdev")]
    Mybloxx,
}

pub fn detect(backup: &Backup, rules: &[Rule]) -> Result<Plan> {
    let entries = backup.entries()?;
    let mut plan = Plan { deletes: vec![], edits: vec![] };
    for rule in rules {
        println!("== {rule:?}");
        match rule {
            Rule::Mybloxx => mybloxx::detect(backup, &entries, &mut plan)?,
        }
    }
    Ok(plan)
}
