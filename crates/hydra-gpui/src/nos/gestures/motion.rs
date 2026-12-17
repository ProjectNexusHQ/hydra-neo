//! One history step per swipe. Direction is the movement of the content.
#[derive(Default)]
pub(super) struct Motion {
    x: f32,
    y: f32,
    axis: Option<Axis>,
}

#[derive(Clone, Copy)]
enum Axis {
    Scroll,
    History,
    Finished,
}

#[derive(Debug, PartialEq)]
pub(super) enum Action {
    Scroll(f32),
    Back,
    Forward,
    None,
}

impl Motion {
    pub(super) fn advance(&mut self, dx: f32, dy: f32, inertia: bool) -> Action {
        self.x += dx;
        self.y += dy;
        let mut step = dy;
        if self.axis.is_none() {
            if self.x.abs().max(self.y.abs()) < 10.0 {
                return Action::None;
            }
            // Bias diagonals toward scrolling and lock until the gesture ends.
            self.axis = Some(if self.x.abs() > 1.75 * self.y.abs() {
                Axis::History
            } else {
                Axis::Scroll
            });
            step = self.y;
        }
        match self.axis {
            Some(Axis::Scroll) => Action::Scroll(step),
            Some(Axis::History) if inertia => {
                self.axis = Some(Axis::Finished);
                Action::None
            }
            Some(Axis::History) if self.x.abs() >= 84.0 => {
                self.axis = Some(Axis::Finished);
                if self.x > 0.0 { Action::Back } else { Action::Forward }
            }
            _ => Action::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_step_in_each_direction() {
        for (sign, expected) in [(1., Action::Back), (-1., Action::Forward)] {
            let mut m = Motion::default();
            assert_eq!(m.advance(60. * sign, 1., false), Action::None);
            assert_eq!(m.advance(26. * sign, -2., false), expected);
            assert_eq!(m.advance(120. * sign, 0., false), Action::None);
            assert_eq!(m.advance(-300. * sign, 0., true), Action::None);
        }
    }

    #[test]
    fn vertical_scroll_keeps_initial_distance_and_inertia() {
        let mut m = Motion::default();
        assert_eq!(m.advance(3., -5., false), Action::None);
        assert_eq!(m.advance(10., -7., false), Action::Scroll(-12.));
        assert_eq!(m.advance(95., -8., false), Action::Scroll(-8.));
        assert_eq!(m.advance(0., -5., true), Action::Scroll(-5.));
    }

    #[test]
    fn short_swipes_and_inertia_never_navigate() {
        let mut m = Motion::default();
        assert_eq!(m.advance(-58., 0., false), Action::None);
        assert_eq!(m.advance(-40., 0., true), Action::None);
        assert_eq!(m.advance(-5., 0., false), Action::None);
    }
}
