#[cfg(not(test))]
pub const fn cell_budget() -> usize {
    usize::MAX
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    thread_local! {
        static CELL_BUDGET: Cell<usize> = const { Cell::new(usize::MAX) };
    }

    pub fn cell_budget() -> usize {
        CELL_BUDGET.with(Cell::get)
    }

    pub fn set_cell_budget(limit: usize) -> CellBudget {
        let previous = CELL_BUDGET.with(Cell::get);

        CELL_BUDGET.with(|budget| budget.set(limit));

        CellBudget(previous)
    }

    #[derive(Debug)]
    pub struct CellBudget(usize);

    impl Drop for CellBudget {
        fn drop(&mut self) {
            CELL_BUDGET.with(|budget| budget.set(self.0));
        }
    }
}

#[cfg(test)]
pub use tests::{CellBudget, cell_budget, set_cell_budget};
