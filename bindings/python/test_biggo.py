import subprocess
import unittest

import biggo


class BiggoTest(unittest.TestCase):
    def test_transform(self):
        code = 'write_csv(read_csv<{ city: string, n: int }>("-") |> derive(double = n * 2), "-")'
        data = [{"city": "กรุงเทพ,ไทย", "n": 3}, {"city": 'A"B', "n": 7}]
        rows = biggo.transform(code, data)
        self.assertEqual([r["double"] for r in rows], ["6", "14"])
        self.assertEqual([r["city"] for r in rows], [r["city"] for r in data])

    def test_literal_csv_text(self):
        code = 'write_csv(read_csv<{ city: string, n: int }>("-"), "-")'
        rows = [{"city": "a\rb\r\nc", "n": "1"}, {"city": "=1+1", "n": "2"}]
        self.assertEqual(biggo.transform(code, rows), rows)
        with self.assertRaises(ValueError):
            biggo.transform(code, [{1: "a", "1": "b"}])

    def test_arguments_and_errors(self):
        self.assertEqual(biggo.run("print(args()[0])", "an argument"), "an argument\n")
        with self.assertRaises(subprocess.CalledProcessError) as failure:
            biggo.run("print(unknown_variable)", "private-argument")
        self.assertNotIn("private-argument", str(failure.exception))
        self.assertNotIn("unknown_variable", str(failure.exception))
        self.assertIn("unknown_variable", failure.exception.stderr)


if __name__ == "__main__":
    unittest.main()
