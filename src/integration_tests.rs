use crate::error::Result;
use crate::striping::{calculate_allocation_plan, execute_revert, execute_striping};
use std::fs;
use std::io::Write;
use tempfile::TempDir;

fn create_test_file(dir: &std::path::Path, name: &str, size_mb: u64) -> Result<()> {
    let path = dir.join(name);
    let mut f = fs::File::create(&path)?;
    let size_bytes = size_mb * 1024 * 1024;
    let payload = vec![0x42u8; size_bytes as usize];
    f.write_all(&payload)?;
    f.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod integration_tests {
    use super::*;

    #[test]
    fn test_striping_plan_calculation() -> Result<()> {
        let src_dir = TempDir::new()?;
        let dst_dir = TempDir::new()?;

        // Create test files large enough to exceed threshold
        create_test_file(src_dir.path(), "file1.ucas", 200)?;
        create_test_file(src_dir.path(), "file2.pak", 150)?;
        create_test_file(src_dir.path(), "small.txt", 0)?;

        let threshold = 100 * 1024 * 1024; // 100 MB
        let excl_list: Vec<String> = vec!["exe".to_string(), "dll".to_string()];
        let media_list: Vec<String> = vec![];

        let plan = calculate_allocation_plan(
            src_dir.path(),
            &[dst_dir.path().to_path_buf()],
            threshold,
            &excl_list,
            &media_list,
            false,
            false,
        )
        .ok_or_else(|| crate::error::SymStripeError::Validation {
            context: "No plan generated".into(),
        })?;

        assert!(!plan.files.is_empty(), "Should have files in plan");
        assert!(plan.total_drives >= 2, "Should have at least 2 drives");

        Ok(())
    }

    #[test]
    fn test_striping_with_ue5_companions() -> Result<()> {
        let src_dir = TempDir::new()?;
        let dst_dir = TempDir::new()?;

        // Create .ucas with companion files - large enough to exceed threshold
        create_test_file(src_dir.path(), "game_content.ucas", 200)?;
        create_test_file(src_dir.path(), "game_content.utoc", 50)?;
        create_test_file(src_dir.path(), "game_content.sig", 10)?;
        create_test_file(src_dir.path(), "game_content.pak", 100)?;

        let threshold = 50 * 1024 * 1024; // 50 MB
        let excl_list: Vec<String> = vec![];
        let media_list: Vec<String> = vec![];

        let plan = calculate_allocation_plan(
            src_dir.path(),
            &[dst_dir.path().to_path_buf()],
            threshold,
            &excl_list,
            &media_list,
            false,
            true, // UE5 safe mode
        )
        .ok_or_else(|| crate::error::SymStripeError::Validation {
            context: "No plan generated".into(),
        })?;

        assert!(
            !plan.files.is_empty(),
            "Should have files in plan with UE5 safe mode"
        );

        Ok(())
    }

    #[test]
    fn test_execute_striping_and_revert() -> Result<()> {
        let src_dir = TempDir::new()?;
        let dst_dir = TempDir::new()?;

        // Create a file large enough to be moved
        create_test_file(src_dir.path(), "test_large.ucas", 5)?;

        let threshold = 1 * 1024 * 1024; // 1 MB
        let excl_list: Vec<String> = vec![];
        let media_list: Vec<String> = vec![];

        let plan = calculate_allocation_plan(
            src_dir.path(),
            &[dst_dir.path().to_path_buf()],
            threshold,
            &excl_list,
            &media_list,
            false,
            false,
        )
        .ok_or_else(|| crate::error::SymStripeError::Validation {
            context: "No plan generated".into(),
        })?;

        assert!(!plan.files.is_empty(), "Should have files in plan");

        // Check that at least one file is targeted for moving
        let files_in_plan = plan.files.len();
        assert!(files_in_plan > 0, "Should have files in plan");

        // Execute striping
        let _moved = execute_striping(
            src_dir.path(),
            &[dst_dir.path().to_path_buf()],
            plan,
            true, // keep_backup
            false,
            |_, _, _, _| {},
        )?;

        // Execute revert - should succeed
        let _reverted = execute_revert(src_dir.path(), |_, _, _| {})?;

        Ok(())
    }

    #[test]
    fn test_calculate_allocation_plan_empty_source() -> Result<()> {
        let src_dir = TempDir::new()?;
        let dst_dir = TempDir::new()?;

        // Empty source directory - should return None
        let threshold = 1 * 1024 * 1024;
        let excl_list: Vec<String> = vec![];
        let media_list: Vec<String> = vec![];

        let plan = calculate_allocation_plan(
            src_dir.path(),
            &[dst_dir.path().to_path_buf()],
            threshold,
            &excl_list,
            &media_list,
            false,
            false,
        );

        assert!(plan.is_none(), "Empty source should return None plan");

        Ok(())
    }
}
