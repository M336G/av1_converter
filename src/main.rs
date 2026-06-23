use dotenv::dotenv;
use essi_ffmpeg::FFmpeg;
use std::{env, path::PathBuf, process, time::Duration};
use tokio::{fs, time::sleep};

#[tokio::main]
async fn main() {
    // Load environment variables from .env
    dotenv().ok();

    // Get PROCESS_PATH from environment variables
    let process_path: PathBuf = match env::var("PROCESS_PATH") {
        Ok(path) => path.into(),
        Err(_) => {
            eprintln!("PROCESS_PATH environment variable must be set!");
            process::exit(1);
        }
    };

    // Initialize all the miscellaneous directories we need after
    let processing_path = process_path.join("processing");
    let processed_path = process_path.join("processed");
    let failed_path = process_path.join("failed");

    // Well create them too ofc
    fs::create_dir_all(&processing_path).await.unwrap();
    fs::create_dir_all(&processed_path).await.unwrap();
    fs::create_dir_all(&failed_path).await.unwrap();

    // Get ENABLE_NVIDIA_SPEEDUP from environment variables
    let enable_nvidia_speedup = env::var("ENABLE_NVIDIA_SPEEDUP")
        .map(|value| matches!(value.to_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false);

    // Get ENABLE_NVIDIA_NVENC from environment variables
    let enable_nvidia_nvenc = env::var("ENABLE_NVIDIA_NVENC")
        .map(|value| matches!(value.to_lowercase().as_str(), "1" | "true"))
        .unwrap_or(false);

    // If FFmpeg isn't there download it
    if let Some((handle, mut progress)) = FFmpeg::auto_download().await.unwrap() {
        let progress_task = tokio::spawn(async move {
            println!("Downloading FFmpeg...");
            while let Some(progress) = progress.recv().await {
                println!("Downloaded: {:?}...", progress);
            }
            println!("Downloaded FFmpeg!");
        });

        handle.await.unwrap().unwrap();
        progress_task.await.unwrap();
    }

    println!("Converter started! Processing files in: {:?}", process_path);
    if enable_nvidia_speedup {
        println!("Enabled NVIDIA decoding speedup arguments");
    }
    if enable_nvidia_nvenc {
        println!("Enabled NVIDIA's AV1_NVENC encoder");
    }

    loop {
        // Iterate over every file in the directory where files need to be processed
        let mut files = match fs::read_dir(&process_path).await {
            Ok(directory) => directory,
            Err(error) => {
                eprintln!("Failed to read PROCESS_PATH: {:?}", error);
                sleep(Duration::from_secs(30)).await;
                continue;
            }
        };

        while let Ok(Some(entry)) = files.next_entry().await {
            let file_source_path = entry.path();

            // Make sure we're actually processing a file
            if !file_source_path.is_file() {
                continue;
            }

            // Try getting the file name (without the extension)
            let Some(file_name) = file_source_path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };

            // Try getting the file extension, literally only useful for possible errors later on lol
            let Some(original_ext) = file_source_path.extension().and_then(|s| s.to_str()) else {
                continue;
            };

            // Just initializing all the different paths needed later now
            let file_processing_path = processing_path.join(file_source_path.file_name().unwrap());
            let file_temp_path = processing_path.join(format!("{}_temp.mkv", file_name));
            let file_final_path = processed_path.join(format!("{}.mkv", file_name));

            println!("Processing: {:?}", file_source_path.file_name().unwrap());

            // Move the file to the processing directory
            if let Err(error) = fs::rename(&file_source_path, &file_processing_path).await {
                eprintln!(
                    "Failed to move {:?} to processing directory: {:?}",
                    &file_name, error
                );
                continue;
            }

            // Now's the actual conversion magic...
            let conversion_result = tokio::task::spawn_blocking({
                let input_path = file_processing_path.clone();
                let output_path = file_temp_path.clone();

                move || {
                    let mut ffmpeg = FFmpeg::new()
                        .stderr(process::Stdio::inherit());

                    if enable_nvidia_speedup {
                        ffmpeg = ffmpeg
                            .arg("-hwaccel").arg("cuda");
                    }

                    ffmpeg = ffmpeg.input_with_file(input_path.into()).done();

                    ffmpeg = ffmpeg
                        .arg("-map").arg("0:v:0")
                        .arg("-map").arg("0:a?")
                        .arg("-map").arg("0:s?");

                    if enable_nvidia_nvenc {
                        ffmpeg = ffmpeg
                            .arg("-c:v").arg("av1_nvenc");
                    } else {
                        ffmpeg = ffmpeg
                            .arg("-c:v").arg("libsvtav1");
                    }

                    ffmpeg = ffmpeg
                        .arg("-c:a").arg("libopus")
                        .arg("-b:a").arg("128k")
                        .arg("-y")
                        .output_as_file(output_path.into())
                        .done();

                    let mut cmd = ffmpeg
                        .start()
                        .expect("Failed to start ffmpeg");
                    cmd.wait()
                }
            }).await;

            // Annnnd finally check the result!
            match conversion_result {
                // The conversion was successful
                Ok(Ok(_)) => {
                    if let Err(error) = fs::rename(&file_temp_path, &file_final_path).await {
                        eprintln!(
                            "Failed to move {} to processed directory: {:?}",
                            file_name, error
                        );
                    } else {
                        if let Err(error) = fs::remove_file(&file_processing_path).await {
                            eprintln!(
                                "Failed to delete original {} from processing directory: {:?}",
                                file_name, error
                            );
                        }

                        println!("Successfully converted {}!", file_name);
                    }
                }

                // The conversion failed
                Ok(Err(error)) => {
                    eprintln!("FFmpeg failed for {}: {:?}", file_name, error);

                    let failed_file = failed_path.join(format!("{}.{}", file_name, original_ext));

                    if let Err(error) = fs::rename(&file_processing_path, &failed_file).await {
                        eprintln!(
                            "Failed to move {} to failed directory: {:?}",
                            file_name, error
                        );
                    }
                    if let Err(error) = fs::remove_file(&file_temp_path).await {
                        eprintln!(
                            "Failed to delete temporary {} from processing directory: {:?}",
                            file_name, error
                        );
                    }
                }

                // There was an error with the task itself
                Err(error) => {
                    eprintln!("Failed converting {}: {:?}", file_name, error);

                    let failed_file = failed_path.join(format!("{}.{}", file_name, original_ext));

                    if let Err(error) = fs::rename(&file_processing_path, &failed_file).await {
                        eprintln!(
                            "Failed to move {} to failed directory: {:?}",
                            file_name, error
                        );
                    }
                    if let Err(error) = fs::remove_file(&file_temp_path).await {
                        eprintln!(
                            "Failed to delete temporary {} from processing directory: {:?}",
                            file_name, error
                        );
                    }
                }
            }

            break;
        }

        sleep(Duration::from_secs(5)).await;
    }
}