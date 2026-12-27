//! A phone's cameras as the page lists them: the front one first, which a call wants, each with
//! the name a person knows it by.

use super::{CameraDevice, Facing};

/// One camera of the phone.
pub(crate) struct Lens {
    pub id: String,
    /// None: one plugged in.
    pub facing: Option<Facing>,
}

/// `lenses` as the page lists them. The first is the system's choice.
pub(crate) fn devices(mut lenses: Vec<Lens>) -> Vec<CameraDevice> {
    lenses.sort_by_key(|l| match l.facing {
        Some(Facing::User) => 0,
        Some(Facing::Environment) => 1,
        None => 2,
    });
    let mut list: Vec<CameraDevice> = Vec::with_capacity(lenses.len());
    for Lens { id, facing } in lenses {
        let name = match facing {
            Some(Facing::User) => "Front camera",
            Some(Facing::Environment) => "Back camera",
            None => "Camera",
        };
        let label = match list.iter().filter(|d| d.facing == facing).count() {
            0 => name.to_string(),
            n => format!("{name} {}", n + 1),
        };
        list.push(CameraDevice { id, label, facing });
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_phones_front_camera_comes_first_and_each_has_a_name() {
        let lens = |id: &str, facing| Lens {
            id: id.into(),
            facing,
        };
        let (front, back) = (Some(Facing::User), Some(Facing::Environment));
        let list = devices(vec![
            lens("0", back),
            lens("9", None),
            lens("1", front),
            lens("2", back),
        ]);
        let shown: Vec<_> = list.iter().map(|d| (&*d.id, &*d.label)).collect();
        assert_eq!(
            shown,
            [
                ("1", "Front camera"),
                ("0", "Back camera"),
                ("2", "Back camera 2"),
                ("9", "Camera"),
            ]
        );
    }
}
