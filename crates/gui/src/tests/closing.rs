use super::*;

#[test]
fn the_first_close_saves() {
    assert_eq!(Closing::No.close(), (Closing::Saving, Close::Save));
}

#[test]
fn a_second_close_while_the_save_is_pending_exits_at_once() {
    // The first close's save may be stuck behind a vault that never answers.
    assert_eq!(Closing::Saving.close(), (Closing::Saving, Close::Exit));
}

#[test]
fn a_close_after_a_failed_save_tries_once_more_briefly() {
    assert_eq!(
        Closing::SaveFailed.close(),
        (Closing::FinalSave, Close::FinalSave)
    );
    // A close during that last try doesn't wait for it.
    assert_eq!(
        Closing::FinalSave.close(),
        (Closing::FinalSave, Close::Exit)
    );
}

#[test]
fn closing_again_while_the_kept_copies_are_named_quits() {
    assert_eq!(Closing::Leaving.close(), (Closing::Leaving, Close::Exit));
}
