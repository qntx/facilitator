//! Durable ATA sponsorship accounting inside one network object.

use std::cell::RefCell;
use std::num::NonZeroU32;

use facilitator_core::sponsor::{self, MAX_PAYERS_PER_DAY, SponsorLimits, SponsorStoreError};
use r402::core::BoxFuture;
use r402::core::error::{Fault, FaultKind};
use r402::core::network::Network;
use worker::send::SendWrapper;

use crate::imp::ledger::DurableSql;
use crate::imp::runtime::JsClock;

/// The per-object durable sponsorship budget.
pub(crate) struct DurableSponsor {
    connection: SendWrapper<RefCell<DurableSql>>,
    limits: SponsorLimits,
    clock: JsClock,
}

impl std::fmt::Debug for DurableSponsor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DurableSponsor")
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl DurableSponsor {
    /// Creates or opens the sponsorship tables in the object's SQLite storage.
    pub(crate) fn open(
        storage: &worker::durable::Storage,
        max_per_payer_per_day: NonZeroU32,
    ) -> Result<Self, SponsorStoreError> {
        let mut connection = DurableSql::new(storage);
        sponsor::initialise(&mut connection)?;
        Ok(Self {
            connection: SendWrapper::new(RefCell::new(connection)),
            limits: SponsorLimits {
                per_payer: max_per_payer_per_day.get(),
                payers_per_day: MAX_PAYERS_PER_DAY,
            },
            clock: JsClock,
        })
    }
}

impl r402::svm::sponsor::SponsorBudget for DurableSponsor {
    fn charge<'a>(
        &'a self,
        network: &'a Network,
        payer: &'a solana_address::Address,
        accounts: usize,
    ) -> BoxFuture<'a, Result<bool, Fault>> {
        Box::pin(async move {
            let Ok(mut connection) = self.connection.try_borrow_mut() else {
                return Err(Fault::bare(FaultKind::Ledger));
            };
            sponsor::charge(
                &mut *connection,
                &self.clock,
                self.limits,
                network,
                payer,
                accounts,
            )
        })
    }
}
