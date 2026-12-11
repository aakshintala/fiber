//! Text from one row of a terminal grid.

use crate::support::pty::Grid;

/// The row's cell symbols joined, including trailing blank cells.
pub(crate) fn row_text(grid: &Grid, y: u16) -> String {
    let (width, _) = grid.size();
    (0..width).map(|x| grid.cell(x, y).symbol).collect()
}
