import unittest
from decimal import Decimal

from paper_risk import estimate_isolated_liquidation_price, stop_precedes_liquidation


class IsolatedLiquidationEstimateTests(unittest.TestCase):
    def test_long_estimate_respects_leverage_and_mmr(self):
        result = estimate_isolated_liquidation_price("1000", "LONG", "20", "0.004")
        self.assertEqual(result, Decimal("1000") * Decimal("0.95") / Decimal("0.996"))

    def test_short_estimate_respects_leverage_and_mmr(self):
        result = estimate_isolated_liquidation_price("1000", "SHORT", "20", "0.004")
        self.assertEqual(result, Decimal("1000") * Decimal("1.05") / Decimal("1.004"))

    def test_long_stop_must_be_above_liquidation_with_buffer(self):
        self.assertTrue(stop_precedes_liquidation("LONG", "970", "954", "1000"))
        self.assertFalse(stop_precedes_liquidation("LONG", "950", "954", "1000"))

    def test_short_stop_must_be_below_liquidation_with_buffer(self):
        self.assertTrue(stop_precedes_liquidation("SHORT", "1030", "1046", "1000"))
        self.assertFalse(stop_precedes_liquidation("SHORT", "1050", "1046", "1000"))


if __name__ == "__main__":
    unittest.main()
