import runpy
import unittest

from support import REPO


class TraceTests(unittest.TestCase):
    def test_sequential_model_reports_the_steps_after_initialization(self) -> None:
        trace = runpy.run_path(str(REPO / "scripts/formal-check"))["trace"]
        output = r'''State 1: <Initial predicate>
/\ pc = "Check"
/\ ready = FALSE

State 2: <Check line 1>
/\ pc = "Store"
/\ ready = TRUE

State 3: <Store line 2>
/\ pc = "Done"
/\ ready = TRUE
'''
        self.assertEqual(trace(output), "      1. main: Check\n      2. main: Store")
