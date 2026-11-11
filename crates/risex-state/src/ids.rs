//! Order sides, order-id bit layouts and unit conversions (R§1.2, R§1.4).

/// `IOrdersManager.OrderSide`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    /// Bid.
    Buy = 0,
    /// Ask.
    Sell = 1,
}
