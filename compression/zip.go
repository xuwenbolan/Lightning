package compression

import (
	"archive/zip"
	"io"
	"os"
	"path/filepath"
)

// Compressor 是压缩模块的核心结构体
type Compressor struct{}

// NewCompressor 创建一个新的 Compressor 实例
func NewCompressor() *Compressor {
	return &Compressor{}
}

// CompressFile 将单个文件压缩并返回 io.Reader，用于边压缩边传输
func (c *Compressor) CompressFile(filePath string) (io.Reader, error) {
	pipeReader, pipeWriter := io.Pipe()

	go func() {
		defer pipeWriter.Close() // 确保管道写入在函数结束时关闭

		zipWriter := zip.NewWriter(pipeWriter)
		defer func() {
			zipWriter.Close() // 确保 ZIP 写入在函数结束时关闭
		}()

		// 获取文件的父目录，用于计算相对路径
		dirPath := filepath.Dir(filePath)

		// 使用 addFileToZip 函数添加文件到 ZIP
		if err := c.addFileToZip(zipWriter, dirPath, filePath); err != nil {
			pipeWriter.CloseWithError(err)
			return
		}
	}()

	return pipeReader, nil
}

func (c *Compressor) CompressDirectory(dirPath string) (io.Reader, error) {
	pipeReader, pipeWriter := io.Pipe()

	go func() {
		defer pipeWriter.Close() // Ensure the pipe writer is closed at the end

		zipWriter := zip.NewWriter(pipeWriter)
		defer zipWriter.Close() // Ensure the ZIP writer is closed at the end

		// Use filepath.Walk to traverse the directory
		err := filepath.Walk(dirPath, func(path string, info os.FileInfo, err error) error {
			if err != nil {
				return err
			}
			// If it's a directory, skip it
			if info.IsDir() {
				return nil
			}

			// Get relative path
			relPath, err := filepath.Rel(dirPath, path)
			if err != nil {
				return err
			}

			// Create ZIP file path
			zipPath := filepath.ToSlash(relPath)

			// Add file to ZIP
			file, err := os.Open(path)
			if err != nil {
				return err
			}
			defer file.Close()

			writer, err := zipWriter.Create(zipPath)
			if err != nil {
				return err
			}

			_, err = io.Copy(writer, file)
			return err
		})

		if err != nil {
			pipeWriter.CloseWithError(err)
			return
		}
	}()

	return pipeReader, nil
}

// addFileToZip 将文件添加到 ZIP 归档中
func (c *Compressor) addFileToZip(zipWriter *zip.Writer, dirPath, filePath string) error {
	// 计算相对路径
	relPath, err := filepath.Rel(dirPath, filePath)
	if err != nil {
		return err
	}

	// 创建 ZIP 文件头
	zipFileWriter, err := zipWriter.Create(relPath)
	if err != nil {
		return err
	}

	// 打开原文件并将内容复制到 ZIP 文件
	file, err := os.Open(filePath)
	if err != nil {
		return err
	}
	defer file.Close()

	_, err = io.Copy(zipFileWriter, file)
	return err
}
