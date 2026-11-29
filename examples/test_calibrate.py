import unittest
from fractions import Fraction

import calibrate
from calibrate import HEIGHT, MAX_CODE, WIDTH


class Schedule(unittest.TestCase):
    def test_every_state_is_a_valid_frame(self):
        for s in [calibrate.AIM] + calibrate.schedule():
            self.assertEqual(len(s.codes), WIDTH * HEIGHT, s.name)
            self.assertTrue(all(0 <= c <= MAX_CODE for c in s.codes), s.name)
            self.assertTrue(1 <= s.brightness <= 255, s.name)

    def test_references_light_their_share_of_the_window(self):
        leds = calibrate.window_leds()
        for name, (codes, share) in calibrate.REFERENCES.items():
            lit = sum(codes[x + WIDTH * y] == MAX_CODE for x, y in leds)
            self.assertEqual(Fraction(lit, len(leds)), Fraction(share).limit_denominator(9), name)

    def test_sampled_duties_cover_the_dark_end_and_are_reachable(self):
        duties = calibrate.sampled_duties()
        self.assertEqual(duties[:calibrate.DARK_DUTIES], list(range(1, calibrate.DARK_DUTIES + 1)))
        self.assertEqual(duties, sorted(set(duties)))
        for d in duties:
            self.assertEqual(calibrate.PWM[calibrate.CODE_FOR[d]], d)
        spaced = duties[calibrate.DARK_DUTIES - 1:]
        self.assertLess(max(b / a for a, b in zip(spaced, spaced[1:])), 1.25)

    def test_each_brightness_shows_every_sampled_duty_and_reference(self):
        names = {f"duty:{d}" for d in calibrate.sampled_duties()} | set(calibrate.REFERENCES)
        states = calibrate.schedule()
        for b in calibrate.BRIGHTNESSES:
            self.assertEqual({s.name for s in states if s.brightness == b and s.name in names}, names)

    def test_lattices_light_every_led_once_per_step(self):
        states = calibrate.schedule()
        for b in calibrate.LATTICE_BRIGHTNESSES:
            hits = [0] * (WIDTH * HEIGHT)
            for s in states:
                if s.name.startswith("lattice") and s.brightness == b:
                    hits = [h + (c > 0) for h, c in zip(hits, s.codes)]
            self.assertEqual(set(hits), {1})

    def test_two_sync_flashes_bracket_the_sequence(self):
        names = [s.name for s in calibrate.schedule()]
        self.assertEqual(names.count("sync"), 2)
        self.assertEqual(names[0], "dark")
        self.assertEqual(names[-1], "dark")

    def test_marker_tells_every_flip_apart(self):
        m = calibrate.MARKER
        flips = [lambda x, y: (WIDTH - 1 - x, y), lambda x, y: (x, HEIGHT - 1 - y),
                 lambda x, y: (WIDTH - 1 - x, HEIGHT - 1 - y)]
        for flip in flips:
            moved = [m[flip(x, y)[0] + WIDTH * flip(x, y)[1]] for y in range(HEIGHT) for x in range(WIDTH)]
            self.assertNotEqual(tuple(moved), m)


if __name__ == "__main__":
    unittest.main()
