const PREFERRED_WIDTH_DIP: i32 = 120;
const MINIMUM_WIDTH_DIP: i32 = 96;
const GAP_DIP: i32 = 8;
/// At fractional scales UI Automation reports the first notification button one pixel left of
/// the notification area that contains it.
const ROUNDING_PIXELS: i32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }

    pub fn contains(&self, other: &Rect) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }
}

/// Where a widget goes on its taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    NotificationArea,
    Left,
}

/// Taskbar geometry in physical pixels, relative to the taskbar's top-left corner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskbarGeometry {
    pub height: i32,
    pub dpi: u32,
    pub notification_left: i32,
    pub obstacles: Vec<Rect>,
}

impl TaskbarGeometry {
    /// The obstacle that limits the free space. Tooltips belong to the taskbar as well but float
    /// above it, where they cannot collide with a widget.
    pub fn last_obstacle(&self) -> Option<&Rect> {
        self.obstacles_before_notification_area()
            .max_by_key(|obstacle| obstacle.right)
    }

    fn obstacles_before_notification_area(&self) -> impl Iterator<Item = &Rect> {
        self.obstacles
            .iter()
            .filter(|obstacle| obstacle.bottom > 0 && obstacle.top < self.height)
            .filter(|obstacle| obstacle.left < self.notification_left - ROUNDING_PIXELS)
    }

    /// A 16:9 area of the taskbar's height, or `None` when it does not fit.
    pub fn place_video(&self, side: Side) -> Option<Rect> {
        let width = self.height * 16 / 9;
        self.place(side, width, width)
    }

    /// An area for the chart, which can shrink, or `None` when it does not fit.
    pub fn place_chart(&self, side: Side) -> Option<Rect> {
        self.place(
            side,
            to_pixels(MINIMUM_WIDTH_DIP, self.dpi),
            to_pixels(PREFERRED_WIDTH_DIP, self.dpi),
        )
    }

    /// What is left for the next widget after one was placed at `area`.
    pub fn without(mut self, area: Rect, side: Side) -> Self {
        match side {
            Side::NotificationArea => self.notification_left = area.left,
            Side::Left => self.obstacles.push(area),
        }
        self
    }

    fn place(&self, side: Side, minimum_width: i32, preferred_width: i32) -> Option<Rect> {
        let gap = to_pixels(GAP_DIP, self.dpi);
        let end = self.notification_left - gap;
        let (left, right) = match side {
            Side::NotificationArea => {
                // An obstacle reaching into the notification area leaves no room.
                let last_obstacle_right = self.last_obstacle().map_or(0, |last| last.right);
                (last_obstacle_right + gap, end)
            }
            Side::Left => self.first_room(minimum_width, gap, end),
        };
        let width = (right - left).min(preferred_width);
        if width < minimum_width {
            return None;
        }
        let left = match side {
            Side::NotificationArea => right - width,
            Side::Left => left,
        };
        Some(Rect {
            left,
            top: 0,
            right: left + width,
            bottom: self.height,
        })
    }

    /// The first room from the left with this width, or else the last one. That is not at the edge
    /// when the Start button or the Widgets button is there.
    fn first_room(&self, minimum_width: i32, gap: i32, end: i32) -> (i32, i32) {
        let mut obstacles: Vec<_> = self.obstacles_before_notification_area().collect();
        obstacles.sort_by_key(|obstacle| obstacle.left);
        let mut left = gap;
        for obstacle in obstacles {
            let right = obstacle.left - gap;
            if right - left >= minimum_width {
                return (left, right);
            }
            left = left.max(obstacle.right + gap);
        }
        (left, end)
    }
}

pub fn to_pixels(dip: i32, dpi: u32) -> i32 {
    dip * dpi as i32 / 96
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place_widget(taskbar: &TaskbarGeometry) -> Option<Rect> {
        taskbar.place_chart(Side::NotificationArea)
    }

    /// The horizontal extent of the video and of the chart on the same taskbar.
    fn place_both(
        taskbar: &TaskbarGeometry,
        video_side: Side,
        chart_side: Side,
    ) -> [Option<(i32, i32)>; 2] {
        let video = taskbar.place_video(video_side);
        let mut rest = taskbar.clone();
        if let Some(area) = video {
            rest = rest.without(area, video_side);
        }
        [video, rest.place_chart(chart_side)].map(|area| area.map(|area| (area.left, area.right)))
    }

    fn taskbar(dpi: u32, last_button_right: i32, notification_left: i32) -> TaskbarGeometry {
        let button = |left, right| Rect {
            left,
            top: 0,
            right,
            bottom: 48,
        };
        TaskbarGeometry {
            height: 48,
            dpi,
            notification_left,
            obstacles: vec![
                button(600, last_button_right),
                button(notification_left, notification_left + 32),
            ],
        }
    }

    #[test]
    fn uses_preferred_width_next_to_notification_area() {
        let rect = place_widget(&taskbar(96, 1335, 1697)).unwrap();
        assert_eq!((rect.left, rect.right), (1569, 1689));
        assert_eq!(rect.height(), 48);
    }

    #[test]
    fn a_maximized_window_does_not_contain_the_monitor() {
        let rect = |left, top, right, bottom| Rect {
            left,
            top,
            right,
            bottom,
        };
        let monitor = rect(0, 0, 1920, 1080);
        assert!(rect(0, 0, 1920, 1080).contains(&monitor));
        assert!(!rect(-8, -8, 1928, 1040).contains(&monitor));
    }

    #[test]
    fn scales_with_dpi() {
        let rect = place_widget(&taskbar(144, 1000, 1697)).unwrap();
        assert_eq!((rect.width(), rect.right), (180, 1685));
    }

    #[test]
    fn shrinks_without_touching_the_last_button() {
        let rect = place_widget(&taskbar(96, 1575, 1697)).unwrap();
        assert_eq!((rect.left, rect.right), (1583, 1689));
    }

    #[test]
    fn hides_below_minimum_width() {
        assert!(place_widget(&taskbar(96, 1585, 1697)).is_some());
        assert_eq!(place_widget(&taskbar(96, 1586, 1697)), None);
    }

    #[test]
    fn ignores_a_notification_button_rounded_to_the_left() {
        let mut taskbar = taskbar(144, 1090, 1587);
        taskbar.obstacles[1].left = 1586;
        let rect = place_widget(&taskbar).unwrap();
        assert_eq!((rect.left, rect.right), (1395, 1575));
    }

    #[test]
    fn hides_when_an_obstacle_reaches_the_notification_area() {
        assert_eq!(place_widget(&taskbar(96, 1700, 1697)), None);
    }

    #[test]
    fn ignores_a_tooltip_above_the_taskbar() {
        let mut taskbar = taskbar(96, 1335, 1697);
        taskbar.obstacles.push(Rect {
            left: 1650,
            top: -40,
            right: 1760,
            bottom: -8,
        });
        assert!(place_widget(&taskbar).is_some());
    }

    #[test]
    fn places_the_widget_left_of_the_video() {
        let areas = place_both(
            &taskbar(96, 1335, 1697),
            Side::NotificationArea,
            Side::NotificationArea,
        );
        assert_eq!(areas, [Some((1604, 1689)), Some((1476, 1596))]);
    }

    fn leftmost_video(obstacles: &[(i32, i32)]) -> Option<i32> {
        let mut taskbar = taskbar(96, 1335, 1697);
        taskbar.obstacles = obstacles
            .iter()
            .map(|&(left, right)| Rect {
                left,
                top: 0,
                right,
                bottom: 48,
            })
            .collect();
        taskbar.place_video(Side::Left).map(|area| area.left)
    }

    #[test]
    fn puts_the_video_at_the_left_edge() {
        assert_eq!(leftmost_video(&[(1291, 1335), (586, 631)]), Some(8));
    }

    #[test]
    fn puts_the_video_after_what_is_at_the_left_edge() {
        assert_eq!(leftmost_video(&[(0, 150), (586, 1335)]), Some(158));
        // Too narrow between the buttons, so it goes behind them.
        assert_eq!(leftmost_video(&[(0, 150), (250, 1335)]), Some(1343));
        assert_eq!(leftmost_video(&[(0, 150), (250, 1600)]), None);
    }

    #[test]
    fn keeps_the_chart_away_from_a_video_on_the_left() {
        let mut taskbar = taskbar(96, 1335, 1697);
        let areas = place_both(&taskbar, Side::Left, Side::NotificationArea);
        assert_eq!(areas, [Some((8, 93)), Some((1569, 1689))]);
        // Only the room behind the buttons is wide enough for the video.
        taskbar.obstacles[0].left = 80;
        let areas = place_both(&taskbar, Side::Left, Side::NotificationArea);
        assert_eq!(areas, [Some((1343, 1428)), Some((1569, 1689))]);
    }

    #[test]
    fn puts_the_chart_on_the_left() {
        let mut taskbar = taskbar(96, 1335, 1697);
        let areas = place_both(&taskbar, Side::NotificationArea, Side::Left);
        assert_eq!(areas, [Some((1604, 1689)), Some((8, 128))]);
        let areas = place_both(&taskbar, Side::Left, Side::Left);
        assert_eq!(areas, [Some((8, 93)), Some((101, 221))]);
        taskbar.obstacles[0].left = 120;
        let place = |taskbar: &TaskbarGeometry| {
            let area = taskbar.place_chart(Side::Left)?;
            Some((area.left, area.right))
        };
        assert_eq!(place(&taskbar), Some((8, 112)));
        taskbar.obstacles[0].left = 100;
        assert_eq!(place(&taskbar), Some((1343, 1463)));
        taskbar.obstacles[0].right = 1600;
        assert_eq!(place(&taskbar), None);
    }

    #[test]
    fn shrinks_and_hides_the_widget_before_the_video() {
        let areas = place_both(
            &taskbar(96, 1470, 1697),
            Side::NotificationArea,
            Side::NotificationArea,
        );
        assert_eq!(areas, [Some((1604, 1689)), Some((1478, 1596))]);
        let areas = place_both(
            &taskbar(96, 1500, 1697),
            Side::NotificationArea,
            Side::NotificationArea,
        );
        assert_eq!(areas, [Some((1604, 1689)), None]);
        assert_eq!(
            place_both(
                &taskbar(96, 1600, 1697),
                Side::NotificationArea,
                Side::NotificationArea
            ),
            [None, None]
        );
    }
}
