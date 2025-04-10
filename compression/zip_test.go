package compression

import (
	"archive/zip"
	"bytes"
	"io"
	"os"
	"path/filepath"
	"testing"
)

// Helper function to read zip content and verify files inside
func verifyZipContent(t *testing.T, reader io.Reader, expectedFiles map[string]string) {
	tempBuffer := new(bytes.Buffer)
	_, err := io.Copy(tempBuffer, reader)
	if err != nil {
		t.Fatalf("Failed to copy compressed data: %v", err)
	}

	zipReader, err := zip.NewReader(bytes.NewReader(tempBuffer.Bytes()), int64(tempBuffer.Len()))
	if err != nil {
		t.Fatalf("Failed to open zip reader: %v", err)
	}

	if len(zipReader.File) != len(expectedFiles) {
		t.Fatalf("Expected %d files in zip, got %d", len(expectedFiles), len(zipReader.File))
	}

	for _, f := range zipReader.File {
		expectedContent, found := expectedFiles[f.Name]
		if !found {
			t.Errorf("Unexpected file %s in zip", f.Name)
			continue
		}

		rc, err := f.Open()
		if err != nil {
			t.Errorf("Failed to open file %s in zip: %v", f.Name, err)
			continue
		}
		content, err := io.ReadAll(rc)
		rc.Close()
		if err != nil {
			t.Errorf("Failed to read file %s in zip: %v", f.Name, err)
			continue
		}

		if string(content) != expectedContent {
			t.Errorf("File %s content mismatch, expected %s but got %s", f.Name, expectedContent, string(content))
		}
	}
}

// TestCompressFile tests the CompressFile function
func TestCompressFile(t *testing.T) {
	compressor := NewCompressor()

	// Create a temporary file with known content
	tempFile, err := os.CreateTemp("", "testfile-*.txt")
	if err != nil {
		t.Fatalf("Failed to create temp file: %v", err)
	}
	defer os.Remove(tempFile.Name())

	content := "Hello, world!"
	if _, err := tempFile.Write([]byte(content)); err != nil {
		t.Fatalf("Failed to write to temp file: %v", err)
	}
	if err := tempFile.Close(); err != nil {
		t.Fatalf("Failed to close temp file: %v", err)
	}

	// Compress the file and verify content
	reader, err := compressor.CompressFile(tempFile.Name())
	if err != nil {
		t.Fatalf("CompressFile returned error: %v", err)
	}

	expectedFiles := map[string]string{
		filepath.Base(tempFile.Name()): content,
	}
	verifyZipContent(t, reader, expectedFiles)
}

// TestCompressDirectory tests the CompressDirectory function
func TestCompressDirectory(t *testing.T) {
	compressor := NewCompressor()

	// Create a temporary directory with files
	tempDir, err := os.MkdirTemp("", "testdir")
	if err != nil {
		t.Fatalf("Failed to create temp dir: %v", err)
	}
	defer os.RemoveAll(tempDir)

	files := map[string]string{
		"file1.txt": "This is file 1",
		"file2.txt": "This is file 2",
	}

	expectedFiles := make(map[string]string)
	for name, content := range files {
		filePath := filepath.Join(tempDir, name)
		if err := os.WriteFile(filePath, []byte(content), 0644); err != nil {
			t.Fatalf("Failed to write file %s: %v", name, err)
		}
		expectedFiles[name] = content
	}

	// Compress the directory and verify content
	reader, err := compressor.CompressDirectory(tempDir)
	if err != nil {
		t.Fatalf("CompressDirectory returned error: %v", err)
	}
	verifyZipContent(t, reader, expectedFiles)
}
