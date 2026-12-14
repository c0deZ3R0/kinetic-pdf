//! Single-use, window-local image transfers tied to an immutable document target.
//! PATH: src/app/control/content/image/upload.rs
//! CONSUMED BY: content dispatch and the image import worker launcher

use super::*;
use base64::prelude::*;
use std::time::Duration;

const IDLE: Duration = Duration::from_secs(300);

pub(in crate::app::control) struct Upload {
    id: String,
    target: DocumentTarget,
    deadline: Instant,
    total: usize,
    bytes: Vec<u8>,
}

impl Imports {
    pub(super) fn expire_upload(&mut self, target: Option<&DocumentTarget>) {
        if self.upload.as_ref().is_some_and(|u| Some(&u.target) != target || Instant::now() >= u.deadline) {
            self.upload = None;
        }
    }

    fn check_upload(&mut self, id: &str) -> Result<&mut Upload, Error> {
        self.upload.as_mut().filter(|u| u.id == id).ok_or_else(|| invalid("Unknown or expired image upload; start again"))
    }

    pub(super) fn take_upload(&mut self, id: &str) -> Result<Vec<u8>, Error> {
        self.check_upload(id)?;
        self.upload.take_if(|u| u.bytes.len() == u.total).map(|u| u.bytes)
            .ok_or_else(|| invalid("Image upload is not complete"))
    }
}

impl App {
    pub(in crate::app::control::content) fn stage_image(&mut self, id: Option<String>, offset: usize, total: usize, mut chunk: Vec<u8>) -> Result<Reply, Error> {
        let target = self.control_target().ok_or_else(|| invalid("Open a document first"))?;
        let state = &mut self.control.clip_batches.images;
        state.expire_upload(Some(&target));
        if !(1..=MAX_ENCODED_BYTES).contains(&total) || !(1..=api::content::MAX_CHUNK_BYTES).contains(&chunk.len()) {
            return Err(invalid("Use 1 byte to 32 MiB total and nonempty chunks up to 1 MiB"));
        }
        if chunk.len() > total.saturating_sub(offset) { return Err(invalid("Chunk exceeds image size")); }
        let deadline = Instant::now() + IDLE;
        let u = if let Some(id) = id {
            let u = state.check_upload(&id)?;
            if u.total != total || u.bytes.len() != offset { return Err(invalid("Use the original total_bytes and the last next_offset")); }
            u.bytes.extend_from_slice(&chunk);
            u.deadline = deadline;
            u
        } else {
            if offset != 0 { return Err(invalid("First chunk must start at offset 0")); }
            if state.upload.is_some() { return Err(Error::new(ErrorCode::Busy, "Finish or cancel the pending image upload first")); }
            let mut token = [0; 16];
            getrandom::fill(&mut token).map_err(|_| Error::new(ErrorCode::Failed, "Could not create upload id"))?;
            // Reuse the decoded buffer for a single chunk; never grow past the declared cap.
            chunk.try_reserve_exact(total - chunk.len()).map_err(|_| Error::new(ErrorCode::Failed, "Not enough memory for image upload"))?;
            state.upload.insert(Upload { id: BASE64_URL_SAFE_NO_PAD.encode(token), target, total, bytes: chunk, deadline })
        };
        self.ctx.request_repaint_after(IDLE);
        Ok(Reply::ImageUploaded { upload_id: u.id.clone(), next_offset: u.bytes.len(), complete: u.bytes.len() == total })
    }

    pub(in crate::app::control::content) fn cancel_upload(&mut self, id: &str) -> Result<Reply, Error> {
        let state = &mut self.control.clip_batches.images;
        state.check_upload(id)?;
        state.upload = None;
        Ok(Reply::UploadCancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn begin(app: &mut App) -> String {
        let Reply::ImageUploaded { upload_id, next_offset: 1, complete: false } = app.stage_image(None, 0, 2, vec![b'a']).unwrap() else { panic!() };
        upload_id
    }

    #[test]
    fn chunks_are_bounded_ordered_and_single_use() {
        let (mut app, _) = crate::app::tests::app_with_a_document();
        let before = app.control_target();
        assert!(app.stage_image(None, 0, MAX_ENCODED_BYTES + 1, vec![b'a']).is_err());
        assert!(app.stage_image(None, 0, 2, vec![]).is_err());
        let id = begin(&mut app);
        assert!(app.control.clip_batches.images.take_upload(&id).is_err());
        for (offset, total) in [(0, 2), (2, 2), (1, 3), (usize::MAX, 2)] {
            assert!(app.stage_image(Some(id.clone()), offset, total, vec![b'b']).is_err());
        }
        assert!(matches!(app.stage_image(Some(id.clone()), 1, 2, vec![b'b']), Ok(Reply::ImageUploaded { complete: true, .. })));
        assert_eq!(app.control.clip_batches.images.take_upload(&id).unwrap(), b"ab");
        assert!(app.control.clip_batches.images.take_upload(&id).is_err());
        assert_eq!(app.control_target(), before);
    }

    #[test]
    fn cancellation_expiry_revocation_and_target_changes_discard_bytes() {
        let (mut app, _) = crate::app::tests::app_with_a_document();
        let id = begin(&mut app);
        assert!(app.cancel_upload("other").is_err());
        app.cancel_upload(&id).unwrap();
        begin(&mut app);
        app.control.clip_batches.images.upload.as_mut().unwrap().deadline = Instant::now();
        app.advance_image_import();
        assert!(app.control.clip_batches.images.upload.is_none());
        begin(&mut app);
        app.control.clear_assistant_state();
        assert!(app.control.clip_batches.images.upload.is_none());
        begin(&mut app);
        app.doc.as_mut().unwrap().arrange.insert_blank(0, [50., 50.]);
        app.advance_image_import();
        assert!(app.control.clip_batches.images.upload.is_none());
    }
}
