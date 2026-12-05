//! What the `--qa` driver reads from the code snippet sheet. Only `crate::qa` calls these.

use rigel_codegen::Target;

use super::CodegenView;

impl CodegenView {
    /// The selected language.
    pub fn qa_target(&self) -> Target {
        self.target
    }

    /// The snippet shown, or the error shown instead.
    pub fn qa_snippet(&self) -> Result<String, String> {
        self.snippet.clone()
    }
}
