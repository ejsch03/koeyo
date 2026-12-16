use super::*;

const fn area(x: i32, y: i32, width: i32, height: i32) -> Area {
    Area {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn pictures_fit_in() {
    let room = area(10, 20, 1600, 1000);
    assert_eq!(room.fit((1920, 1080)), area(10, 70, 1600, 900));
    assert_eq!(room.fit((500, 1000)), area(560, 20, 500, 1000));
    assert_eq!(room.fit((50, 100)), area(560, 20, 500, 1000));
    // Nearly its own size is its own size.
    assert_eq!(room.fit((1602, 1001)), area(9, 20, 1602, 1001));
    assert_eq!(room.fit((0, 0)), room);
    assert_eq!(area(0, 0, 0, 0).fit((1920, 1080)), area(0, 0, 0, 0));
}
